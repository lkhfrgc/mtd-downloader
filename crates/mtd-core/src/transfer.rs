use crate::api::{
    DownloadEvent, DownloadResult, PlanInfo, ProbeResult, ProgressUpdate, RunOptions, SegmentProgress,
};
use crate::error::{reqwest_error, ErrorInfo, MtdError};
use crate::http::{self, HttpContext};
use crate::lock::TargetLock;
use crate::paths::{append_suffix, available_path, part_paths};
use crate::rate::RateLimiter;
use crate::state::{self, SegmentState, StateFile};
use crate::validate::normalize_url;
use crate::{now_iso, ConflictPolicy, DownloadSpec};
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

type Events = broadcast::Sender<DownloadEvent>;

fn emit(events: &Events, event: DownloadEvent) {
    let _ = events.send(event);
}

fn emit_phase(events: &Events, phase: &str) {
    emit(events, DownloadEvent::Phase { phase: phase.to_string() });
}

fn emit_warning(events: &Events, message: impl Into<String>) {
    emit(events, DownloadEvent::Warning { message: message.into() });
}

fn segment_progress(segments: &[SegmentState]) -> Vec<SegmentProgress> {
    segments
        .iter()
        .map(|segment| SegmentProgress { start: segment.start, end: segment.end, done: segment.done })
        .collect()
}

fn timeout_duration(seconds: f64) -> Duration {
    Duration::from_secs_f64(if seconds.is_finite() { seconds.clamp(1.0, 600.0) } else { 30.0 })
}

fn retry_delay(failures: u32, retry_after: Option<f64>) -> Duration {
    let seconds = retry_after
        .unwrap_or_else(|| 0.45 * 2f64.powi(failures.saturating_sub(1).min(5) as i32))
        .clamp(0.05, 30.0);
    let jitter = rand::random::<f64>() * 0.15;
    Duration::from_secs_f64(seconds + jitter)
}

async fn wait_retry(delay: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(delay) => true,
        _ = cancel.cancelled() => false,
    }
}

enum AttemptFail {
    Cancelled,
    Retry { error: MtdError, retry_after: Option<f64> },
    Fatal(MtdError),
}

fn classify_request_error(error: MtdError) -> AttemptFail {
    if matches!(error.code.as_str(), "network_error" | "timeout") {
        AttemptFail::Retry { error, retry_after: None }
    } else {
        AttemptFail::Fatal(error)
    }
}

fn join_error(context: &str, error: tokio::task::JoinError) -> MtdError {
    MtdError::new("unexpected", format!("{context} task failed: {error}"))
}

fn duration_secs(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

fn effective_connections(spec: &DownloadSpec, probe: &ProbeResult) -> u32 {
    if !probe.supports_range || spec.no_range {
        return 0;
    }
    let Some(total) = probe.total_size else { return 0 };
    if total == 0 {
        return 0;
    }
    let chunk = spec.min_chunk_size.clamp(64 * 1024, 64 * 1024 * 1024).max(1);
    let fit = (total / chunk).max(1).min(u32::MAX as u64) as u32;
    spec.connections.clamp(1, 32).min(fit.max(1))
}

fn initial_segment_count(spec: &DownloadSpec, effective: u32) -> usize {
    if effective == 0 {
        return 0;
    }
    if spec.adaptive && effective > 1 {
        (effective / 2).max(1) as usize
    } else {
        effective as usize
    }
}

fn make_segments(total: u64, count: usize) -> Vec<SegmentState> {
    let count = count.max(1) as u64;
    let count = count.min(total.max(1));
    let base = total / count;
    let remainder = total % count;
    let mut segments = Vec::with_capacity(count as usize);
    let mut position = 0u64;
    for index in 0..count {
        let size = base + u64::from(index < remainder);
        segments.push(SegmentState { start: position, end: position + size, done: 0 });
        position += size;
    }
    segments
}

fn segments_are_valid(segments: &[SegmentState], total: u64) -> bool {
    let mut position = 0u64;
    for segment in segments {
        if segment.start != position
            || segment.end <= segment.start
            || segment.done > segment.end - segment.start
        {
            return false;
        }
        position = segment.end;
    }
    position == total
}

fn strong_etag(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|etag| !etag.is_empty() && !etag.starts_with("W/"))
}

/// Resume only when bytes can be tied to the same representation. A strong
/// ETag is preferred; Last-Modified is a fallback when no strong ETag exists.
/// Weak ETags are never treated as identity proof. Supplying the expected final
/// SHA-256 is also accepted as an end-to-end guard: a mixed representation will
/// fail verification instead of being published.
fn resume_identity_matches(state: &StateFile, probe: &ProbeResult, expected_sha: bool) -> bool {
    let old_etag = strong_etag(state.etag.as_deref());
    let new_etag = strong_etag(probe.etag.as_deref());
    if let (Some(old), Some(new)) = (old_etag, new_etag) {
        if old != new {
            return false;
        }
        return true;
    }
    if let (Some(old), Some(new)) = (state.last_modified.as_deref(), probe.last_modified.as_deref()) {
        if old == new {
            return true;
        }
        return false;
    }
    expected_sha
}

fn state_compatible(
    state: &StateFile,
    probe: &ProbeResult,
    spec: &DownloadSpec,
    out: &Path,
    part: &Path,
    expected_sha: bool,
) -> bool {
    if !state.validate() || state.mode != "multi" {
        return false;
    }
    let Some(total) = probe.total_size else { return false };
    if total == 0 || !probe.supports_range || state.total_size != Some(total) {
        return false;
    }
    if absolute(&state.path) != absolute(out) {
        return false;
    }
    if normalize_url(&state.url).map(|url| url.to_string()).ok().as_deref() != Some(probe.url.as_str()) {
        return false;
    }
    if fs::metadata(part).map(|metadata| metadata.len() != total).unwrap_or(true) {
        return false;
    }
    if !segments_are_valid(&state.segments, total) {
        return false;
    }
    resume_identity_matches(state, probe, expected_sha)
}

fn state_snapshot(
    template: &StateFile,
    segments: &[SegmentState],
    bytes: u64,
    connections: u32,
) -> StateFile {
    let mut snapshot = template.clone();
    snapshot.version = crate::CONTRACT_SCHEMA;
    snapshot.segments = segments.to_vec();
    snapshot.bytes = bytes;
    snapshot.connections = connections;
    snapshot.updated_at = now_iso();
    snapshot
}

async fn checkpoint_async(part: PathBuf, state_path: PathBuf, state: StateFile) -> Result<(), MtdError> {
    tokio::task::spawn_blocking(move || state::persist_checkpoint(&part, &state_path, &state))
        .await
        .map_err(|error| join_error("checkpoint", error))?
}

fn hash_file(path: &Path) -> Result<(u64, String), MtdError> {
    use std::io::Read;
    let mut file = File::open(path).map_err(|error| MtdError::io("open file for SHA-256", error))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(|error| MtdError::io("read file for SHA-256", error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

async fn hash_file_async(path: PathBuf) -> Result<(u64, String), MtdError> {
    tokio::task::spawn_blocking(move || hash_file(&path))
        .await
        .map_err(|error| join_error("hash", error))?
}

fn result_base(spec: &DownloadSpec, probe: Option<&ProbeResult>, started: Instant) -> DownloadResult {
    let mut result =
        DownloadResult::failure(spec, MtdError::new("unexpected", "download did not finish"), started);
    result.error = None;
    if let Some(probe) = probe {
        result.url = Some(probe.url.clone());
        result.final_url = Some(probe.final_url.clone());
        result.total_bytes = probe.total_size;
        result.range_supported = Some(probe.supports_range);
        result.connections = effective_connections(spec, probe);
    }
    result
}

fn result_with_error(mut result: DownloadResult, error: MtdError) -> DownloadResult {
    result.ok = false;
    result.status = "error".into();
    result.error = Some(error.info());
    result
}

fn paused_result(mut result: DownloadResult, bytes: u64) -> DownloadResult {
    result.ok = false;
    result.status = "paused".into();
    result.bytes = bytes;
    result.error = Some(ErrorInfo {
        code: "interrupted".into(),
        message: "download paused; partial data is kept for resume".into(),
        hint: None,
    });
    result
}

fn completed_result(
    mut result: DownloadResult,
    state: &StateFile,
    sha256: Option<String>,
    path: &Path,
    status: &str,
    warnings: Vec<String>,
) -> DownloadResult {
    result.ok = true;
    result.status = status.to_string();
    result.path = Some(path.display().to_string());
    result.bytes = state.done_bytes();
    result.total_bytes = state.total_size.or(Some(state.done_bytes()));
    result.sha256 = sha256;
    result.error = None;
    result.warnings = warnings;
    result
}

fn cleanup_artifacts(out: &Path) -> Result<(), MtdError> {
    let (part, state_path) = part_paths(out);
    state::remove_if_exists(&state_path)?;
    state::remove_if_exists(&append_suffix(&state_path, ".tmp"))?;
    state::remove_if_exists(&part)?;
    Ok(())
}

fn existing_success(
    mut result: DownloadResult,
    out: &Path,
    bytes: u64,
    sha256: Option<String>,
    started: Instant,
) -> DownloadResult {
    result.ok = true;
    result.status = "already_exists".into();
    result.path = Some(out.display().to_string());
    result.bytes = bytes;
    result.sha256 = sha256;
    result.error = None;
    result.duration_seconds = duration_secs(started);
    result
}

fn attach_partial(result: &mut DownloadResult, out: &Path) {
    let (part, state_path) = part_paths(out);
    if let Ok(state) = state::read_state_file(&state_path) {
        result.bytes = state.done_bytes();
        result.total_bytes = state.total_size;
    } else if let Ok(metadata) = fs::metadata(&part) {
        result.bytes = metadata.len();
    }
    result.path = Some(out.display().to_string());
}

pub(crate) async fn run_download(
    spec: DownloadSpec,
    options: RunOptions,
    cancel: CancellationToken,
    events: Events,
    started: Instant,
) -> DownloadResult {
    let mut result = result_base(&spec, None, started);
    let normalized = match normalize_url(&spec.url) {
        Ok(url) => url.to_string(),
        Err(error) => return result_with_error(result, error),
    };
    let expected_sha = match crate::validate::validate_sha256(spec.expected_sha256.as_deref()) {
        Ok(sha) => sha,
        Err(error) => return result_with_error(result, error),
    };

    emit_phase(&events, "probing");
    let (probe, http_context) = match http::probe_inner(&spec).await {
        Ok(value) => value,
        Err(error) => return result_with_error(result, error),
    };
    result = result_base(&spec, Some(&probe), started);
    let mut warnings = probe.warnings.clone();
    result.warnings = warnings.clone();
    for warning in &warnings {
        emit_warning(&events, warning.clone());
    }
    let effective = effective_connections(&spec, &probe);
    let initial_count = initial_segment_count(&spec, effective);
    let directory =
        absolute(if spec.directory.as_os_str().is_empty() { Path::new(".") } else { &spec.directory });
    let policy = if spec.overwrite { ConflictPolicy::Overwrite } else { spec.conflict };

    if spec.dry_run {
        let mut out = directory.join(&probe.filename);
        if policy == ConflictPolicy::Rename {
            out = available_path(&out);
        }
        let plan = PlanInfo {
            url: probe.url.clone(),
            final_url: probe.final_url.clone(),
            path: out.display().to_string(),
            filename: probe.filename.clone(),
            total_bytes: probe.total_size,
            connections: effective,
            range_supported: probe.supports_range,
            mode: if effective > 0 { "multi".into() } else { "single".into() },
            segments: initial_count,
            resumable: effective > 0,
        };
        result.ok = true;
        result.status = "dry_run".into();
        result.path = Some(plan.path.clone());
        result.total_bytes = plan.total_bytes;
        result.bytes = 0;
        result.connections = effective;
        result.error = None;
        result.duration_seconds = duration_secs(started);
        result.warnings = warnings;
        result.plan = Some(plan);
        return result;
    }

    if let Err(error) = fs::create_dir_all(&directory) {
        return result_with_error(
            result,
            MtdError::io(format!("create directory {}", directory.display()), error),
        );
    }
    let base_out = directory.join(&probe.filename);
    // A resumable checkpoint belongs to the un-suffixed name. Applying
    // `available_path` before looking for it would treat the task's own .part
    // as a competing file and move a resumed download to "name (1).ext", make
    // the saved state invalid (it points at the old path), and restart from 0.
    // Keep the base name only when there is a compatible checkpoint; a real
    // existing final file still causes the normal rename/conflict behavior.
    let reuse_checkpoint = if policy == ConflictPolicy::Rename && !base_out.exists() {
        let (base_part, base_state_path) = part_paths(&base_out);
        state::read_state_file(&base_state_path).ok().is_some_and(|state| {
            effective > 0
                && state_compatible(&state, &probe, &spec, &base_out, &base_part, expected_sha.is_some())
        })
    } else {
        false
    };
    let out = if policy == ConflictPolicy::Rename && !reuse_checkpoint {
        available_path(&base_out)
    } else {
        base_out
    };
    let _lock = if spec.no_lock {
        None
    } else {
        match TargetLock::acquire(&out) {
            Ok(lock) => Some(lock),
            Err(error) => return result_with_error(result, error),
        }
    };

    // A completed file at the target wins over stale partial artifacts.
    if out.exists() && policy != ConflictPolicy::Overwrite {
        let existing_size = fs::metadata(&out).map(|metadata| metadata.len()).unwrap_or(0);
        if policy == ConflictPolicy::Skip {
            return existing_success(result, &out, existing_size, None, started);
        }
        // Rename selects an unused path before locking; if a racing writer
        // filled it between that check and the lock, treat it as a conflict.
        if policy == ConflictPolicy::Rename {
            let mut error = MtdError::new(
                "target_exists",
                format!("target appeared while preparing {}", out.display()),
            );
            error.hint = Some("retry the task to choose another available name".into());
            result.path = Some(out.display().to_string());
            return result_with_error(result, error);
        }
        if let Some(expected) = expected_sha.as_ref() {
            let (_, actual) = match hash_file_async(out.clone()).await {
                Ok(value) => value,
                Err(error) => return result_with_error(result, error),
            };
            if &actual == expected {
                return existing_success(result, &out, existing_size, Some(actual), started);
            }
            let mut error = MtdError::hinted(
                "verification_failed",
                format!("existing file SHA-256 does not match: expected {expected}, got {actual}"),
                "use --overwrite or choose Rename to download a fresh copy",
            );
            if error.hint.is_none() {
                error.hint = None;
            }
            result.path = Some(out.display().to_string());
            return result_with_error(result, error);
        }
        if probe.total_size == Some(existing_size) {
            let sha = if spec.no_hash {
                None
            } else {
                match hash_file_async(out.clone()).await {
                    Ok((_, sha)) => Some(sha),
                    Err(error) => return result_with_error(result, error),
                }
            };
            return existing_success(result, &out, existing_size, sha, started);
        }
        let error = MtdError::hinted(
            "target_exists",
            format!("target file already exists with a different size: {}", out.display()),
            "choose Rename, enable overwrite (--overwrite), or change the destination",
        );
        result.path = Some(out.display().to_string());
        return result_with_error(result, error);
    }

    let (part, state_path) = part_paths(&out);
    let mut resumed_from = 0u64;
    let mut restarted = false;
    let mut resume_state: Option<StateFile> = None;
    let artifacts_present = part.exists() || state_path.exists();

    if policy == ConflictPolicy::Overwrite {
        if let Err(error) = cleanup_artifacts(&out) {
            return result_with_error(result, error);
        }
    } else if artifacts_present {
        let loaded = state::read_state_file(&state_path).ok();
        if let Some(previous) = loaded.as_ref().filter(|state| state.verification_failed) {
            let _ = previous;
            let error = MtdError::hinted(
                "verification_failed",
                "the saved partial file previously failed SHA-256 verification",
                "use overwrite/redownload to start clean, or rename the output; the failed partial is retained until you do",
            );
            result.path = Some(out.display().to_string());
            return result_with_error(result, error);
        }
        if let Some(state) = loaded.filter(|state| {
            effective > 0 && state_compatible(state, &probe, &spec, &out, &part, expected_sha.is_some())
        }) {
            resumed_from = state.done_bytes();
            resume_state = Some(state);
        } else {
            if let Err(error) = cleanup_artifacts(&out) {
                return result_with_error(result, error);
            }
            restarted = true;
            let warning =
                "Existing partial data could not be verified against this resource; restarting from zero."
                    .to_string();
            emit_warning(&events, warning.clone());
            warnings.push(warning);
        }
    }
    result.resumed_from_bytes = resumed_from;
    result.restarted = restarted;
    result.connections = effective;

    let use_multi = effective > 0 && probe.total_size.unwrap_or(0) > 0;
    let global = options.shared_limiter.clone();
    let mut completed_state: Option<StateFile> = None;
    let mut paused_state: Option<StateFile> = None;
    let mut fall_back_to_single = !use_multi;

    if use_multi {
        let total = probe.total_size.expect("multi mode requires a known total");
        let (initial_segments, state_template) = if let Some(previous) = resume_state.clone() {
            let mut template = previous.clone();
            template.version = crate::CONTRACT_SCHEMA;
            template.final_url = Some(probe.final_url.clone());
            template.etag = probe.etag.clone();
            template.last_modified = probe.last_modified.clone();
            template.supports_range = true;
            template.total_size = Some(total);
            template.path = out.clone();
            template.url = normalized.clone();
            template.connections = effective;
            template.bytes = template.done_bytes();
            template.updated_at = now_iso();
            template.verification_failed = false;
            (template.segments.clone(), template)
        } else {
            let segments = make_segments(total, initial_count);
            let template = StateFile::new_multi(
                &normalized,
                &probe.final_url,
                &out,
                total,
                segments.clone(),
                probe.etag.clone(),
                probe.last_modified.clone(),
                effective,
            );
            (segments, template)
        };
        let initial_done: u64 = initial_segments.iter().map(|segment| segment.done).sum();
        let needed = total.saturating_sub(initial_done);
        if let Ok(free) = fs2::available_space(&directory) {
            if free < needed.saturating_add(16 * 1024 * 1024) {
                let error = MtdError::hinted(
                    "disk_space",
                    format!(
                        "not enough free space in {}: need about {} MiB, have {} MiB",
                        directory.display(),
                        needed.saturating_add(16 * 1024 * 1024) / 1024 / 1024,
                        free / 1024 / 1024
                    ),
                    "free some disk space or choose another destination",
                );
                return result_with_error(result, error);
            }
        }
        let file = if resume_state.is_some() {
            match OpenOptions::new().read(true).write(true).open(&part) {
                Ok(file) => file,
                Err(error) => return result_with_error(result, MtdError::io("open partial file", error)),
            }
        } else {
            match OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&part) {
                Ok(file) => {
                    if let Err(error) = file.set_len(total) {
                        return result_with_error(result, MtdError::io("allocate partial file", error));
                    }
                    file
                }
                Err(error) => return result_with_error(result, MtdError::io("create partial file", error)),
            }
        };
        let save_state = state_template.clone();
        let save_path = state_path.clone();
        if let Err(error) =
            tokio::task::spawn_blocking(move || state::atomic_write_state(&save_path, &save_state))
                .await
                .map_err(|error| join_error("initial state", error))
                .and_then(|result| result)
        {
            return result_with_error(result, error);
        }
        let args = MultiArgs {
            spec: spec.clone(),
            probe: probe.clone(),
            http: http_context.clone(),
            part: part.clone(),
            state_path: state_path.clone(),
            file,
            events: events.clone(),
            cancel: cancel.clone(),
            initial_state: state_template,
            effective,
            global: global.clone(),
        };
        match run_multi(args).await {
            Ok(TransferOutcome::Completed(mut state)) => {
                state.bytes = state.done_bytes();
                completed_state = Some(state);
            }
            Ok(TransferOutcome::Paused(state)) => paused_state = Some(state),
            Err(error) if error.code == "range_lost" => {
                let warning =
                    "The server stopped honoring byte ranges; continuing with a single stream.".to_string();
                emit_warning(&events, warning.clone());
                warnings.push(warning);
                if let Err(cleanup) = cleanup_artifacts(&out) {
                    return result_with_error(result, cleanup);
                }
                restarted = true;
                resumed_from = 0;
                result.resumed_from_bytes = 0;
                result.restarted = true;
                fall_back_to_single = true;
                result.warnings = warnings.clone();
            }
            Err(error) => {
                attach_partial(&mut result, &out);
                result.duration_seconds = duration_secs(started);
                result.warnings = warnings;
                return result_with_error(result, error);
            }
        }
    }

    if fall_back_to_single && completed_state.is_none() && paused_state.is_none() {
        if let Some(total) = probe.total_size {
            if let Ok(free) = fs2::available_space(&directory) {
                if free < total.saturating_add(16 * 1024 * 1024) {
                    let error = MtdError::hinted(
                        "disk_space",
                        format!("not enough free space for {} bytes", total),
                        "free some disk space or choose another destination",
                    );
                    return result_with_error(result, error);
                }
            }
        }
        let args = SingleArgs {
            spec: spec.clone(),
            probe: probe.clone(),
            http: http_context,
            out: out.clone(),
            part: part.clone(),
            state_path: state_path.clone(),
            events: events.clone(),
            cancel: cancel.clone(),
            global,
        };
        match run_single(args).await {
            Ok(TransferOutcome::Completed(state)) => completed_state = Some(state),
            Ok(TransferOutcome::Paused(state)) => paused_state = Some(state),
            Err(error) => {
                attach_partial(&mut result, &out);
                result.duration_seconds = duration_secs(started);
                result.warnings = warnings;
                return result_with_error(result, error);
            }
        }
    }

    if let Some(state) = paused_state {
        result.path = Some(out.display().to_string());
        result.total_bytes = state.total_size.or(probe.total_size);
        result.connections = effective;
        result.duration_seconds = duration_secs(started);
        result.warnings = warnings;
        result = paused_result(result, state.done_bytes());
        emit_phase(&events, "paused");
        return result;
    }

    let mut state = match completed_state {
        Some(state) => state,
        None => {
            return result_with_error(
                result,
                MtdError::new("unexpected", "download ended without a completed state"),
            )
        }
    };
    let mut sha256 = None;
    if !spec.no_hash || expected_sha.is_some() {
        emit_phase(&events, "verifying");
        match hash_file_async(part.clone()).await {
            Ok((_, sha)) => sha256 = Some(sha),
            Err(error) => return result_with_error(result, error),
        }
    }
    if let (Some(expected), Some(actual)) = (expected_sha.as_ref(), sha256.as_ref()) {
        if expected != actual {
            state.verification_failed = true;
            state.updated_at = now_iso();
            let _ = checkpoint_async(part.clone(), state_path.clone(), state.clone()).await;
            let error = MtdError::hinted(
                "verification_failed",
                format!("SHA-256 mismatch: expected {expected}, got {actual}"),
                "the partial file was kept for inspection; redownload with overwrite or choose another destination",
            );
            result.path = Some(out.display().to_string());
            result.bytes = state.done_bytes();
            result.sha256 = sha256;
            result.duration_seconds = duration_secs(started);
            result.warnings = warnings;
            return result_with_error(result, error);
        }
    }

    emit_phase(&events, "finalizing");
    let finalize_part = part.clone();
    let finalize_out = out.clone();
    let finalize = tokio::task::spawn_blocking(move || -> Result<(), MtdError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&finalize_part)
            .map_err(|error| MtdError::io("open part for final flush", error))?;
        file.sync_all().map_err(|error| MtdError::io("flush part before publish", error))?;
        drop(file);
        fs::rename(&finalize_part, &finalize_out).map_err(|error| MtdError::io("publish final file", error))
    })
    .await
    .map_err(|error| join_error("finalize", error))
    .and_then(|result| result);
    if let Err(error) = finalize {
        return result_with_error(result, error);
    }

    let cleanup_state_tmp = append_suffix(&state_path, ".tmp");
    let cleanup_paths = [state_path.clone(), cleanup_state_tmp];
    if let Ok(Err(message)) = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut failures = Vec::new();
        for path in cleanup_paths {
            let mut last = None;
            for _ in 0..5 {
                match fs::remove_file(&path) {
                    Ok(()) => {
                        last = None;
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        last = None;
                        break;
                    }
                    Err(error) => {
                        last = Some(error);
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
            if let Some(error) = last {
                failures.push(format!("{}: {error}", path.display()));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    })
    .await
    {
        warnings.push(format!("download completed, but cleanup needs attention: {message}"));
    }

    if state.total_size.is_none() {
        state.total_size = Some(state.done_bytes());
    }
    let status = if resumed_from > 0 { "resumed" } else { "downloaded" };
    result = completed_result(result, &state, sha256, &out, status, warnings);
    result.resumed_from_bytes = resumed_from;
    result.restarted = restarted;
    result.duration_seconds = duration_secs(started);
    emit_phase(&events, "completed");
    result
}

// ---------------------------------------------------------------------------
// Multi-stream transfer with a coordinator-owned segment table
// ---------------------------------------------------------------------------

enum TransferOutcome {
    Completed(StateFile),
    Paused(StateFile),
}

struct MultiArgs {
    spec: DownloadSpec,
    probe: ProbeResult,
    http: HttpContext,
    part: PathBuf,
    state_path: PathBuf,
    file: File,
    events: Events,
    cancel: CancellationToken,
    initial_state: StateFile,
    effective: u32,
    global: Option<Arc<RateLimiter>>,
}

struct SingleArgs {
    spec: DownloadSpec,
    probe: ProbeResult,
    http: HttpContext,
    out: PathBuf,
    part: PathBuf,
    state_path: PathBuf,
    events: Events,
    cancel: CancellationToken,
    global: Option<Arc<RateLimiter>>,
}

struct Shared {
    segments: Vec<SegmentState>,
    committed: u64,
}

struct WorkerCtx {
    probe: ProbeResult,
    http: HttpContext,
    file: Arc<File>,
    shared: Arc<Mutex<Shared>>,
    cancel: CancellationToken,
    events: Events,
    adaptive: Arc<Adaptive>,
    local: Option<Arc<RateLimiter>>,
    global: Option<Arc<RateLimiter>>,
    retries: u32,
}

struct Adaptive {
    enabled: bool,
    limit: AtomicUsize,
    max_segments: usize,
    min_chunk: u64,
    retry_times: Mutex<VecDeque<Instant>>,
    last_reduce: Mutex<Option<Instant>>,
}

impl Adaptive {
    fn new(enabled: bool, limit: usize, max_segments: usize, min_chunk: u64) -> Self {
        Self {
            enabled,
            limit: AtomicUsize::new(limit.max(1)),
            max_segments: max_segments.max(1),
            min_chunk,
            retry_times: Mutex::new(VecDeque::new()),
            last_reduce: Mutex::new(None),
        }
    }

    fn limit(&self) -> usize {
        self.limit.load(Ordering::SeqCst)
    }

    /// Three retries inside a ten-second window reduce the adaptive ceiling by
    /// one, with a four-second cooldown. Retries still happen regardless: the
    /// limiter only stops adding new parallel streams.
    fn note_retry(&self, events: &Events) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        let should_reduce = {
            let mut times = self.retry_times.lock().unwrap();
            times.retain(|time| now.duration_since(*time) < Duration::from_secs(10));
            times.push_back(now);
            let mut last = self.last_reduce.lock().unwrap();
            let ready = last.map(|time| now.duration_since(time) >= Duration::from_secs(4)).unwrap_or(true);
            if times.len() >= 3 && ready {
                times.clear();
                *last = Some(now);
                true
            } else {
                false
            }
        };
        if should_reduce {
            let old = self.limit.load(Ordering::SeqCst);
            if old > 1 {
                let new = old - 1;
                self.limit.store(new, Ordering::SeqCst);
                emit_warning(
                    events,
                    format!("Network errors detected; adaptive connection limit reduced to {new}."),
                );
            }
        }
    }
}

fn absorb_join(
    joined: Result<(usize, Result<(), MtdError>), tokio::task::JoinError>,
    active: &mut HashSet<usize>,
    first_error: &mut Option<MtdError>,
    cancel: &CancellationToken,
) {
    match joined {
        Ok((id, Ok(()))) => {
            active.remove(&id);
        }
        Ok((id, Err(error))) => {
            active.remove(&id);
            if !cancel.is_cancelled() && first_error.is_none() {
                *first_error = Some(error);
                cancel.cancel();
            }
        }
        Err(error) => {
            if first_error.is_none() {
                *first_error = Some(join_error("range worker", error));
                cancel.cancel();
            }
        }
    }
}

fn pump_workers(
    shared: &Mutex<Shared>,
    active: &mut HashSet<usize>,
    joins: &mut JoinSet<(usize, Result<(), MtdError>)>,
    worker: &Arc<WorkerCtx>,
    limit: usize,
) {
    if active.len() >= limit {
        return;
    }
    let pending: Vec<usize> = {
        let guard = shared.lock().unwrap();
        guard
            .segments
            .iter()
            .enumerate()
            .filter(|(id, segment)| !active.contains(id) && segment.done < segment.end - segment.start)
            .map(|(id, _)| id)
            .collect()
    };
    for id in pending {
        if active.len() >= limit {
            break;
        }
        active.insert(id);
        let worker = Arc::clone(worker);
        joins.spawn(async move { (id, run_worker(worker, id).await) });
    }
}

fn all_segments_done(shared: &Mutex<Shared>) -> bool {
    shared.lock().unwrap().segments.iter().all(|segment| segment.done >= segment.end - segment.start)
}

fn maybe_split(
    shared: &Mutex<Shared>,
    adaptive: &Adaptive,
    active: &HashSet<usize>,
    samples: &mut HashMap<usize, (u64, Instant)>,
    rates: &mut HashMap<usize, f64>,
    now: Instant,
) -> bool {
    if !adaptive.enabled || active.len() >= adaptive.limit() {
        return false;
    }
    for id in active {
        let done = {
            let guard = shared.lock().unwrap();
            guard.segments.get(*id).map(|segment| segment.done)
        };
        let Some(done) = done else { continue };
        if let Some((previous, previous_time)) = samples.insert(*id, (done, now)) {
            let seconds = now.duration_since(previous_time).as_secs_f64();
            if seconds > 0.05 {
                let instantaneous = done.saturating_sub(previous) as f64 / seconds;
                rates
                    .entry(*id)
                    .and_modify(|rate| *rate = 0.45 * instantaneous + 0.55 * *rate)
                    .or_insert(instantaneous);
            }
        }
    }
    samples.retain(|id, _| active.contains(id));
    rates.retain(|id, _| active.contains(id));

    let guard = shared.lock().unwrap();
    if guard.segments.len() >= adaptive.max_segments {
        return false;
    }
    let pending = guard
        .segments
        .iter()
        .enumerate()
        .any(|(id, segment)| !active.contains(&id) && segment.done < segment.end - segment.start);
    if pending {
        // Fill idle slots before looking for slower segments to split.
        return false;
    }
    let candidate = active
        .iter()
        .filter_map(|id| {
            let segment = guard.segments.get(*id)?;
            let length = segment.end - segment.start;
            let remaining = length.saturating_sub(segment.done);
            if remaining < adaptive.min_chunk.saturating_mul(2) {
                return None;
            }
            let rate = *rates.get(id)?;
            Some((rate, *id, segment.start, segment.end, segment.done))
        })
        .min_by(|left, right| left.0.partial_cmp(&right.0).unwrap_or(std::cmp::Ordering::Equal));
    let Some((_, id, start, end, done)) = candidate else { return false };
    let length = end - start;
    let remaining = length - done;
    let new_end = start + done + remaining / 2;
    if new_end <= start + done || new_end >= end {
        return false;
    }
    drop(guard);
    let mut guard = shared.lock().unwrap();
    let Some(segment) = guard.segments.get_mut(id) else { return false };
    if segment.start != start || segment.end != end || segment.done != done {
        return false;
    }
    let old_end = segment.end;
    segment.end = new_end;
    let new_id = guard.segments.len();
    guard.segments.push(SegmentState { start: new_end, end: old_end, done: 0 });
    let _ = new_id;
    true
}

fn response_identity_matches(probe: &ProbeResult, headers: &reqwest::header::HeaderMap) -> bool {
    let header_etag = headers.get(reqwest::header::ETAG).and_then(|value| value.to_str().ok());
    if let (Some(old), Some(new)) = (strong_etag(probe.etag.as_deref()), strong_etag(header_etag)) {
        return old == new;
    }
    let header_modified = headers.get(reqwest::header::LAST_MODIFIED).and_then(|value| value.to_str().ok());
    if let (Some(old), Some(new)) = (probe.last_modified.as_deref(), header_modified) {
        return old == new;
    }
    true
}

async fn write_all_at_async(file: Arc<File>, bytes: Bytes, offset: u64) -> Result<(), MtdError> {
    tokio::task::spawn_blocking(move || write_all_at(&file, &bytes, offset))
        .await
        .map_err(|error| join_error("write", error))?
}

fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> Result<(), MtdError> {
    while !data.is_empty() {
        #[cfg(windows)]
        let written = {
            use std::os::windows::fs::FileExt;
            file.seek_write(data, offset)
        };
        #[cfg(unix)]
        let written = {
            use std::os::unix::fs::FileExt;
            file.write_at(data, offset)
        };
        let written = written.map_err(|error| MtdError::io("write partial file", error))?;
        if written == 0 {
            return Err(MtdError::new("io_error", "could not write the downloaded bytes to disk"));
        }
        offset += written as u64;
        data = &data[written..];
    }
    Ok(())
}

async fn stream_segment(
    ctx: &WorkerCtx,
    segment_id: usize,
    position: u64,
    request_end: u64,
) -> Result<(), AttemptFail> {
    let followed = http::get_followed(&ctx.http, Some((position, request_end)))
        .await
        .map_err(classify_request_error)?;
    let status = followed.response.status();
    if status == StatusCode::PARTIAL_CONTENT {
        // continue below
    } else if status == StatusCode::OK || status == StatusCode::RANGE_NOT_SATISFIABLE {
        return Err(AttemptFail::Fatal(MtdError::hinted(
            "range_lost",
            format!("server stopped returning byte ranges (HTTP {})", status.as_u16()),
            "retry; the engine will continue as a single stream",
        )));
    } else if http::retryable_status(status) {
        return Err(AttemptFail::Retry {
            error: http::status_error(&followed.response),
            retry_after: http::retry_after_secs(followed.response.headers()),
        });
    } else {
        return Err(AttemptFail::Fatal(http::status_error(&followed.response)));
    }
    if http::has_unsupported_encoding(&followed.response) {
        return Err(AttemptFail::Fatal(MtdError::hinted(
            "probe_failed",
            "server encoded the response despite a byte-range request",
            "retry with a server that supports identity-encoded ranges",
        )));
    }
    if !response_identity_matches(&ctx.probe, followed.response.headers()) {
        return Err(AttemptFail::Fatal(MtdError::hinted(
            "resource_changed",
            "the remote resource changed during the download",
            "retry to start a fresh download with the new resource",
        )));
    }
    let range = followed
        .response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(http::parse_content_range)
        .ok_or_else(|| {
            AttemptFail::Fatal(MtdError::new(
                "probe_failed",
                "server returned a range response without a valid Content-Range",
            ))
        })?;
    let (Some(range_start), Some(range_end), range_total) = range else {
        return Err(AttemptFail::Fatal(MtdError::new(
            "probe_failed",
            "server returned an incomplete Content-Range",
        )));
    };
    let expected_total = ctx.probe.total_size.unwrap_or(range_total.unwrap_or(0));
    if range_total != Some(expected_total) {
        return Err(AttemptFail::Fatal(MtdError::hinted(
            "resource_changed",
            "the total size changed during the download",
            "retry to start a fresh download with the new resource",
        )));
    }
    if range_start != position || range_end < range_start || range_end > request_end {
        return Err(AttemptFail::Fatal(MtdError::new(
            "probe_failed",
            format!(
                "server returned an unexpected byte range {}-{} (asked for {position}-{request_end})",
                range_start, range_end
            ),
        )));
    }

    let mut stream = followed.response.bytes_stream();
    let mut position = position;
    loop {
        let next = tokio::select! {
            _ = ctx.cancel.cancelled() => return Err(AttemptFail::Cancelled),
            next = stream.next() => next,
        };
        let Some(chunk) = next else { return Ok(()) };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => return Err(classify_request_error(reqwest_error("read response body", error))),
        };
        if chunk.is_empty() {
            continue;
        }
        let current_end = {
            let guard = ctx.shared.lock().unwrap();
            guard.segments[segment_id].end
        };
        if position >= current_end {
            return Ok(());
        }
        let allowed = ((current_end - position).min(chunk.len() as u64)) as usize;
        if let Some(limiter) = &ctx.local {
            if !limiter.acquire(allowed as u64, &ctx.cancel).await {
                return Err(AttemptFail::Cancelled);
            }
        }
        if let Some(limiter) = &ctx.global {
            if !limiter.acquire(allowed as u64, &ctx.cancel).await {
                return Err(AttemptFail::Cancelled);
            }
        }
        write_all_at_async(Arc::clone(&ctx.file), chunk.slice(..allowed), position)
            .await
            .map_err(AttemptFail::Fatal)?;
        position += allowed as u64;
        let reached_end = {
            let mut guard = ctx.shared.lock().unwrap();
            let (advanced, reached) = {
                let segment = &mut guard.segments[segment_id];
                let length = segment.end - segment.start;
                let target = (position - segment.start).min(length);
                if target > segment.done {
                    let advanced = target - segment.done;
                    segment.done = target;
                    (advanced, position >= segment.end)
                } else {
                    (0, position >= segment.end)
                }
            };
            guard.committed += advanced;
            reached
        };
        if reached_end {
            return Ok(());
        }
    }
}

async fn run_worker(ctx: Arc<WorkerCtx>, segment_id: usize) -> Result<(), MtdError> {
    let mut failures = 0u32;
    loop {
        if ctx.cancel.is_cancelled() {
            return Ok(());
        }
        let state = {
            let guard = ctx.shared.lock().unwrap();
            guard
                .segments
                .get(segment_id)
                .map(|segment| (segment.start + segment.done, segment.end, segment.done))
        };
        let Some((position, segment_end, before_done)) = state else { return Ok(()) };
        if position >= segment_end {
            return Ok(());
        }
        let request_end = segment_end - 1;
        let failure = match stream_segment(&ctx, segment_id, position, request_end).await {
            Ok(()) => {
                let (finished, progressed) = {
                    let guard = ctx.shared.lock().unwrap();
                    let segment = &guard.segments[segment_id];
                    (segment.done >= segment.end - segment.start, segment.done > before_done)
                };
                if finished {
                    return Ok(());
                }
                if progressed {
                    failures = 0;
                    continue;
                }
                AttemptFail::Retry {
                    error: MtdError::new(
                        "download_failed",
                        "server closed the byte range before the segment completed",
                    ),
                    retry_after: None,
                }
            }
            Err(AttemptFail::Cancelled) => return Ok(()),
            Err(AttemptFail::Fatal(error)) => return Err(error),
            Err(failure) => failure,
        };
        let AttemptFail::Retry { error, retry_after } = failure else { unreachable!() };
        let progressed = {
            let guard = ctx.shared.lock().unwrap();
            guard.segments[segment_id].done > before_done
        };
        if progressed {
            failures = 0;
        }
        failures += 1;
        if failures > ctx.retries {
            return Err(error);
        }
        let delay = retry_delay(failures, retry_after);
        ctx.adaptive.note_retry(&ctx.events);
        emit(
            &ctx.events,
            DownloadEvent::Retry {
                attempt: failures,
                delay_ms: delay.as_millis() as u64,
                message: error.message.clone(),
            },
        );
        if !wait_retry(delay, &ctx.cancel).await {
            return Ok(());
        }
    }
}

async fn run_multi(args: MultiArgs) -> Result<TransferOutcome, MtdError> {
    let MultiArgs {
        spec,
        probe,
        http,
        part,
        state_path,
        file,
        events,
        cancel,
        initial_state,
        effective,
        global,
    } = args;
    emit_phase(&events, "downloading");
    let initial_done = initial_state.done_bytes();
    let shared =
        Arc::new(Mutex::new(Shared { segments: initial_state.segments.clone(), committed: initial_done }));
    let min_chunk = spec.min_chunk_size.clamp(64 * 1024, 64 * 1024 * 1024);
    let max_segments = (effective as usize * 8).max(16).max(initial_state.segments.len() + 1).min(4096);
    let adaptive = Arc::new(Adaptive::new(
        spec.adaptive && effective > 1,
        effective as usize,
        max_segments,
        min_chunk,
    ));
    let local = if spec.limit_rate > 0 { Some(Arc::new(RateLimiter::new(spec.limit_rate))) } else { None };
    let worker = Arc::new(WorkerCtx {
        probe: probe.clone(),
        http,
        file: Arc::new(file),
        shared: Arc::clone(&shared),
        cancel: cancel.clone(),
        events: events.clone(),
        adaptive: Arc::clone(&adaptive),
        local,
        global,
        retries: spec.retries.min(20),
    });
    let mut joins: JoinSet<(usize, Result<(), MtdError>)> = JoinSet::new();
    let mut active: HashSet<usize> = HashSet::new();
    let mut first_error: Option<MtdError> = None;
    let mut samples: HashMap<usize, (u64, Instant)> = HashMap::new();
    let mut rates: HashMap<usize, f64> = HashMap::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker.tick().await;
    let mut last_progress = Instant::now();
    let mut last_checkpoint = Instant::now();
    let mut last_adapt = Instant::now();
    let mut last_progress_done = initial_done;
    let mut speed = 0.0f64;
    emit(
        &events,
        DownloadEvent::Progress {
            progress: ProgressUpdate {
                done: initial_done,
                total: probe.total_size,
                speed_bps: 0,
                connections: effective,
                active_connections: 0,
                segments: initial_state.segments.len(),
                segment_progress: segment_progress(&initial_state.segments),
            },
        },
    );

    loop {
        while let Some(joined) = joins.try_join_next() {
            absorb_join(joined, &mut active, &mut first_error, &cancel);
        }
        let all_done = all_segments_done(&shared);
        if all_done && joins.is_empty() {
            break;
        }
        if first_error.is_some() || cancel.is_cancelled() {
            cancel.cancel();
            if joins.is_empty() {
                break;
            }
            let joined = joins.join_next().await;
            if let Some(joined) = joined {
                absorb_join(joined, &mut active, &mut first_error, &cancel);
            }
            continue;
        }
        pump_workers(&shared, &mut active, &mut joins, &worker, effective as usize);
        if joins.is_empty() && !all_segments_done(&shared) {
            let snapshot = {
                let guard = shared.lock().unwrap();
                state_snapshot(&initial_state, &guard.segments, guard.committed, effective)
            };
            if let Err(error) = checkpoint_async(part.clone(), state_path.clone(), snapshot).await {
                return Err(error);
            }
            return Err(MtdError::new("unexpected", "download scheduler stalled with unfinished segments"));
        }
        let mut tick_due = false;
        tokio::select! {
            joined = joins.join_next() => {
                if let Some(joined) = joined {
                    absorb_join(joined, &mut active, &mut first_error, &cancel);
                }
            }
            _ = ticker.tick() => {
                tick_due = true;
            }
        }
        if tick_due {
            let now = Instant::now();
            let (done, segment_states) = {
                let guard = shared.lock().unwrap();
                (guard.committed, guard.segments.clone())
            };
            let segment_count = segment_states.len();
            if now.duration_since(last_progress) >= Duration::from_millis(250) {
                let seconds = now.duration_since(last_progress).as_secs_f64().max(0.001);
                let instantaneous = done.saturating_sub(last_progress_done) as f64 / seconds;
                speed = if speed == 0.0 { instantaneous } else { 0.30 * instantaneous + 0.70 * speed };
                last_progress_done = done;
                last_progress = now;
                emit(
                    &events,
                    DownloadEvent::Progress {
                        progress: ProgressUpdate {
                            done,
                            total: probe.total_size,
                            speed_bps: speed.round() as u64,
                            connections: effective,
                            active_connections: active.len() as u32,
                            segments: segment_count,
                            segment_progress: segment_progress(&segment_states),
                        },
                    },
                );
            }
            if now.duration_since(last_checkpoint) >= Duration::from_millis(500) {
                let snapshot = {
                    let guard = shared.lock().unwrap();
                    state_snapshot(&initial_state, &guard.segments, guard.committed, effective)
                };
                if let Err(error) = checkpoint_async(part.clone(), state_path.clone(), snapshot).await {
                    first_error = Some(error);
                    cancel.cancel();
                }
                last_checkpoint = now;
            }
            if adaptive.enabled
                && now.duration_since(last_adapt) >= Duration::from_millis(650)
                && !all_segments_done(&shared)
            {
                let _ = maybe_split(&shared, &adaptive, &active, &mut samples, &mut rates, now);
                last_adapt = now;
            }
        }
    }

    let (segments, bytes, all_done) = {
        let guard = shared.lock().unwrap();
        let done = guard.segments.iter().all(|segment| segment.done >= segment.end - segment.start);
        (guard.segments.clone(), guard.committed, done)
    };
    let snapshot = state_snapshot(&initial_state, &segments, bytes, effective);
    let checkpoint = checkpoint_async(part, state_path, snapshot.clone()).await;
    if let Some(error) = first_error {
        return Err(error);
    }
    checkpoint?;
    if all_done {
        Ok(TransferOutcome::Completed(snapshot))
    } else {
        Ok(TransferOutcome::Paused(snapshot))
    }
}

// ---------------------------------------------------------------------------
// Single-stream fallback. Pausing keeps the bytes collected so far for
// informational purposes, but a later run starts this mode from zero because
// without Range support there is no safe way to append.
// ---------------------------------------------------------------------------

enum SingleAttempt {
    Completed(StateFile),
    Paused(StateFile),
    Failed(AttemptFail),
}

async fn single_attempt(args: &SingleArgs, mut state: StateFile) -> SingleAttempt {
    let normalized =
        normalize_url(&args.spec.url).map(|url| url.to_string()).unwrap_or_else(|_| args.spec.url.clone());
    let mut file = match tokio::fs::File::create(&args.part).await {
        Ok(file) => file,
        Err(error) => {
            return SingleAttempt::Failed(AttemptFail::Fatal(MtdError::io("create partial file", error)))
        }
    };
    if let Err(error) = checkpoint_async(args.part.clone(), args.state_path.clone(), state.clone()).await {
        return SingleAttempt::Failed(AttemptFail::Fatal(error));
    }
    let followed = match http::get_followed(&args.http, None).await {
        Ok(value) => value,
        Err(error) => return SingleAttempt::Failed(classify_request_error(error)),
    };
    let response = followed.response;
    let status = response.status();
    if !status.is_success() {
        if http::retryable_status(status) {
            return SingleAttempt::Failed(AttemptFail::Retry {
                error: http::status_error(&response),
                retry_after: http::retry_after_secs(response.headers()),
            });
        }
        return SingleAttempt::Failed(AttemptFail::Fatal(http::status_error(&response)));
    }
    if let (Some(expected), Some(actual)) = (args.probe.total_size, response.content_length()) {
        if expected != actual {
            return SingleAttempt::Failed(AttemptFail::Fatal(MtdError::hinted(
                "resource_changed",
                format!("the response size changed from {expected} to {actual} bytes"),
                "retry to start a fresh download with the new resource",
            )));
        }
    }
    if !response_identity_matches(&args.probe, response.headers()) {
        return SingleAttempt::Failed(AttemptFail::Fatal(MtdError::hinted(
            "resource_changed",
            "the remote resource changed during the download",
            "retry to start a fresh download with the new resource",
        )));
    }
    let mut stream = response.bytes_stream();
    let mut done = 0u64;
    let mut speed = 0.0f64;
    let mut last_progress = Instant::now();
    let mut last_progress_done = 0u64;
    let mut last_checkpoint = Instant::now();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker.tick().await;

    loop {
        let tick = {
            let mut tick_due = false;
            let next = tokio::select! {
                biased;
                _ = args.cancel.cancelled() => {
                    let _ = file.flush().await;
                    state.bytes = done;
                    state.updated_at = now_iso();
                    return match checkpoint_async(args.part.clone(), args.state_path.clone(), state.clone()).await {
                        Ok(()) => SingleAttempt::Paused(state),
                        Err(error) => SingleAttempt::Failed(AttemptFail::Fatal(error)),
                    };
                }
                next = stream.next() => Some(next),
                _ = ticker.tick() => {
                    tick_due = true;
                    None
                }
            };
            if tick_due {
                true
            } else if let Some(next) = next {
                match next {
                    Some(Ok(chunk)) => {
                        if chunk.is_empty() {
                            false
                        } else {
                            let length = chunk.len() as u64;
                            if let Some(limiter) = &args.global {
                                if !limiter.acquire(length, &args.cancel).await {
                                    let _ = file.flush().await;
                                    state.bytes = done;
                                    state.updated_at = now_iso();
                                    return match checkpoint_async(
                                        args.part.clone(),
                                        args.state_path.clone(),
                                        state.clone(),
                                    )
                                    .await
                                    {
                                        Ok(()) => SingleAttempt::Paused(state),
                                        Err(error) => SingleAttempt::Failed(AttemptFail::Fatal(error)),
                                    };
                                }
                            }
                            if let Err(error) = file.write_all(&chunk).await {
                                return SingleAttempt::Failed(AttemptFail::Fatal(MtdError::io(
                                    "write partial file",
                                    error,
                                )));
                            }
                            done += length;
                            if let Some(total) = args.probe.total_size {
                                if done > total {
                                    return SingleAttempt::Failed(AttemptFail::Fatal(MtdError::new(
                                        "size_mismatch",
                                        format!("server sent more than the expected {total} bytes"),
                                    )));
                                }
                            }
                            state.bytes = done;
                            let now = Instant::now();
                            if now.duration_since(last_progress) >= Duration::from_millis(250) {
                                let seconds = now.duration_since(last_progress).as_secs_f64().max(0.001);
                                let instantaneous =
                                    done.saturating_sub(last_progress_done) as f64 / seconds;
                                speed = if speed == 0.0 {
                                    instantaneous
                                } else {
                                    0.30 * instantaneous + 0.70 * speed
                                };
                                last_progress = now;
                                last_progress_done = done;
                                emit(
                                    &args.events,
                                    DownloadEvent::Progress {
                                        progress: ProgressUpdate {
                                            done,
                                            total: args.probe.total_size,
                                            speed_bps: speed.round() as u64,
                                            connections: 1,
                                            active_connections: 1,
                                            segments: 1,
                                            segment_progress: Vec::new(),
                                        },
                                    },
                                );
                            }
                            false
                        }
                    }
                    Some(Err(error)) => {
                        let fail = classify_request_error(reqwest_error("read response body", error));
                        if !args.cancel.is_cancelled() {
                            let _ = file.flush().await;
                            state.bytes = done;
                            let _ =
                                checkpoint_async(args.part.clone(), args.state_path.clone(), state.clone())
                                    .await;
                        }
                        return SingleAttempt::Failed(fail);
                    }
                    None => {
                        // End of the response body.
                        let _ = file.flush().await;
                        state.bytes = done;
                        state.updated_at = now_iso();
                        if let Err(error) =
                            checkpoint_async(args.part.clone(), args.state_path.clone(), state.clone())
                                .await
                        {
                            return SingleAttempt::Failed(AttemptFail::Fatal(error));
                        }
                        if let Some(total) = args.probe.total_size {
                            if done != total {
                                return SingleAttempt::Failed(AttemptFail::Retry {
                                    error: MtdError::new(
                                        "size_mismatch",
                                        format!(
                                            "server sent {done} of {total} bytes, then closed the response"
                                        ),
                                    ),
                                    retry_after: None,
                                });
                            }
                        }
                        return SingleAttempt::Completed(state);
                    }
                }
            } else {
                false
            }
        };
        if !tick {
            continue;
        }
        let now = Instant::now();
        let seconds = now.duration_since(last_progress).as_secs_f64().max(0.001);
        let instantaneous = done.saturating_sub(last_progress_done) as f64 / seconds;
        speed = if speed == 0.0 { instantaneous } else { 0.30 * instantaneous + 0.70 * speed };
        last_progress_done = done;
        last_progress = now;
        emit(
            &args.events,
            DownloadEvent::Progress {
                progress: ProgressUpdate {
                    done,
                    total: args.probe.total_size,
                    speed_bps: speed.round() as u64,
                    connections: 1,
                    active_connections: 1,
                    segments: 1,
                    segment_progress: Vec::new(),
                },
            },
        );
        if now.duration_since(last_checkpoint) >= Duration::from_millis(500) {
            let _ = file.flush().await;
            state.bytes = done;
            state.updated_at = now_iso();
            if let Err(error) =
                checkpoint_async(args.part.clone(), args.state_path.clone(), state.clone()).await
            {
                return SingleAttempt::Failed(AttemptFail::Fatal(error));
            }
            last_checkpoint = now;
        }
    }
    #[allow(unreachable_code)]
    SingleAttempt::Completed(state)
}

async fn run_single(args: SingleArgs) -> Result<TransferOutcome, MtdError> {
    emit_phase(&args.events, "downloading");
    let normalized =
        normalize_url(&args.spec.url).map(|url| url.to_string()).unwrap_or_else(|_| args.spec.url.clone());
    let created_at = now_iso();
    let mut failures = 0u32;
    loop {
        if args.cancel.is_cancelled() {
            let state = StateFile::new_single(
                &normalized,
                &args.probe.final_url,
                &args.out,
                args.probe.total_size,
                args.probe.etag.clone(),
                args.probe.last_modified.clone(),
            );
            return Ok(TransferOutcome::Paused(state));
        }
        let mut state = StateFile::new_single(
            &normalized,
            &args.probe.final_url,
            &args.out,
            args.probe.total_size,
            args.probe.etag.clone(),
            args.probe.last_modified.clone(),
        );
        state.created_at = created_at.clone();
        let attempt = single_attempt(&args, state).await;
        match attempt {
            SingleAttempt::Completed(state) => return Ok(TransferOutcome::Completed(state)),
            SingleAttempt::Paused(state) => {
                emit_phase(&args.events, "paused");
                return Ok(TransferOutcome::Paused(state));
            }
            SingleAttempt::Failed(AttemptFail::Fatal(error)) => {
                if args.cancel.is_cancelled() {
                    if let Ok(state) = state::read_state_file(&args.state_path) {
                        return Ok(TransferOutcome::Paused(state));
                    }
                }
                return Err(error);
            }
            SingleAttempt::Failed(AttemptFail::Cancelled) => {
                if let Ok(state) = state::read_state_file(&args.state_path) {
                    return Ok(TransferOutcome::Paused(state));
                }
                return Err(MtdError::new("interrupted", "download paused"));
            }
            SingleAttempt::Failed(AttemptFail::Retry { error, retry_after }) => {
                if args.cancel.is_cancelled() {
                    let state = state::read_state_file(&args.state_path).unwrap_or_else(|_| {
                        StateFile::new_single(
                            &normalized,
                            &args.probe.final_url,
                            &args.out,
                            args.probe.total_size,
                            args.probe.etag.clone(),
                            args.probe.last_modified.clone(),
                        )
                    });
                    return Ok(TransferOutcome::Paused(state));
                }
                let progressed =
                    state::read_state_file(&args.state_path).map(|state| state.bytes > 0).unwrap_or(false);
                if progressed {
                    failures = 0;
                }
                failures += 1;
                if failures > args.spec.retries.min(20) {
                    return Err(error);
                }
                let delay = retry_delay(failures, retry_after);
                emit(
                    &args.events,
                    DownloadEvent::Retry {
                        attempt: failures,
                        delay_ms: delay.as_millis() as u64,
                        message: error.message.clone(),
                    },
                );
                if !wait_retry(delay, &args.cancel).await {
                    let state = state::read_state_file(&args.state_path).unwrap_or_else(|_| {
                        StateFile::new_single(
                            &normalized,
                            &args.probe.final_url,
                            &args.out,
                            args.probe.total_size,
                            args.probe.etag.clone(),
                            args.probe.last_modified.clone(),
                        )
                    });
                    return Ok(TransferOutcome::Paused(state));
                }
            }
        }
    }
}
