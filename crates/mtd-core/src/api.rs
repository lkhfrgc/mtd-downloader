use crate::error::{ErrorInfo, MtdError};
use crate::http;
use crate::lock::TargetLock;
use crate::paths::{available_path, part_paths};
use crate::rate::RateLimiter;
use crate::state::remove_if_exists;
use crate::transfer;
use crate::validate::normalize_url;
use crate::DownloadSpec;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProbeResult {
    pub url: String,
    pub final_url: String,
    pub filename: String,
    pub total_size: Option<u64>,
    pub supports_range: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_disposition: Option<String>,
    pub content_type: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanInfo {
    pub url: String,
    pub final_url: String,
    pub path: String,
    pub filename: String,
    pub total_bytes: Option<u64>,
    pub connections: u32,
    pub range_supported: bool,
    pub mode: String,
    pub segments: usize,
    pub resumable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProgressUpdate {
    pub done: u64,
    pub total: Option<u64>,
    pub speed_bps: u64,
    pub connections: u32,
    pub active_connections: u32,
    pub segments: usize,
    /// Byte ranges owned by the current transfer plan. Empty when a single
    /// streaming response cannot safely expose range progress (for example an
    /// unknown-length response or a fallback stream).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segment_progress: Vec<SegmentProgress>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SegmentProgress {
    /// Inclusive absolute byte offset in the final file.
    pub start: u64,
    /// Exclusive absolute byte offset in the final file.
    pub end: u64,
    /// Bytes written within this range.
    pub done: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DownloadEvent {
    Progress { progress: ProgressUpdate },
    Phase { phase: String },
    Warning { message: String },
    Retry { attempt: u32, delay_ms: u64, message: String },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DownloadResult {
    pub ok: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub connections: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_supported: Option<bool>,
    pub resumed_from_bytes: u64,
    pub restarted: bool,
    pub duration_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl DownloadResult {
    pub fn failure(spec: &DownloadSpec, error: MtdError, started: Instant) -> Self {
        Self {
            ok: false,
            status: "error".into(),
            url: Some(spec.url.clone()),
            final_url: None,
            path: None,
            total_bytes: None,
            bytes: 0,
            sha256: None,
            connections: 0,
            range_supported: None,
            resumed_from_bytes: 0,
            restarted: false,
            duration_seconds: started.elapsed().as_secs_f64(),
            error: Some(error.info()),
            plan: None,
            removed: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

impl DownloadResult {
    pub(crate) fn with_error(mut self, error: MtdError) -> Self {
        self.ok = false;
        self.status = "error".into();
        self.error = Some(error.info());
        self
    }
}

#[derive(Clone, Default)]
pub struct RunOptions {
    /// A limiter shared by all tasks in one CLI batch or desktop queue.
    pub shared_limiter: Option<Arc<RateLimiter>>,
}

pub struct DownloadControl {
    cancel: CancellationToken,
}

impl DownloadControl {
    pub fn pause(&self) {
        self.cancel.cancel();
    }
    pub fn is_paused(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

pub struct DownloadHandle {
    control: DownloadControl,
    events: broadcast::Sender<DownloadEvent>,
    join: tokio::task::JoinHandle<DownloadResult>,
    spec: DownloadSpec,
    started: Instant,
}

impl DownloadHandle {
    pub fn create(
        spec: DownloadSpec,
        options: RunOptions,
        cancel: CancellationToken,
    ) -> (Self, broadcast::Receiver<DownloadEvent>) {
        let (events, receiver) = broadcast::channel(256);
        let control = DownloadControl { cancel: cancel.clone() };
        let spec_clone = spec.clone();
        let emit = events.clone();
        let started = Instant::now();
        let join = tokio::spawn(async move {
            transfer::run_download(spec_clone, options, cancel, emit, started).await
        });
        (Self { control, events, join, spec, started }, receiver)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DownloadEvent> {
        self.events.subscribe()
    }

    pub fn control(&self) -> DownloadControl {
        DownloadControl { cancel: self.control.cancel.clone() }
    }

    /// Resolve after the session has stopped (completed, paused, or failed).
    pub async fn wait(self) -> DownloadResult {
        match self.join.await {
            Ok(result) => result,
            Err(error) => DownloadResult::failure(
                &self.spec,
                MtdError::new("unexpected", format!("download worker stopped unexpectedly: {error}")),
                self.started,
            ),
        }
    }
}

pub fn spawn_download(spec: DownloadSpec, options: RunOptions) -> DownloadHandle {
    let cancel = CancellationToken::new();
    DownloadHandle::create(spec, options, cancel).0
}

/// Standalone probe used by the desktop "new download" preview and the CLI's
/// `--dry-run` path.
pub async fn probe(spec: &DownloadSpec) -> Result<ProbeResult, MtdError> {
    http::probe_inner(spec).await.map(|(probe, _)| probe)
}

pub fn derive_filename_for_url(raw_url: &str) -> Result<String, MtdError> {
    let url = normalize_url(raw_url)?;
    Ok(crate::paths::choose_filename(None, None, &url))
}

pub fn clean_output(final_path: &Path) -> Result<Vec<String>, MtdError> {
    // A live writer owns the same registry lock for the whole session. Hold it
    // while deleting so `--clean` can never pull state out from under a
    // running download. The old output path has no lock of its own; keeping
    // this lock in the app-data registry avoids deleting a contended lock
    // inode. The lock is released at the end of the function.
    let _lock = TargetLock::acquire(final_path)?;
    let (part, state) = part_paths(final_path);
    let tmp = crate::paths::append_suffix(&state, ".tmp");
    let mut removed = Vec::new();
    for path in [&state, &tmp, &part] {
        if path.exists() {
            remove_if_exists(path)?;
            removed.push(path.display().to_string());
        }
    }
    Ok(removed)
}

/// Used by the app to preflight a rename policy without invoking a transfer.
pub fn apply_conflict_policy(path: &Path, policy: crate::ConflictPolicy) -> PathBuf {
    if policy == crate::ConflictPolicy::Rename {
        available_path(path)
    } else {
        path.to_path_buf()
    }
}
