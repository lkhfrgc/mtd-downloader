mod args;
mod output;

use args::{Cli, ConflictArg, ProgressMode};
use clap::Parser;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use mtd_core::{
    clean_output, derive_filename_for_url, normalize_url, parse_rate, parse_size, validate_sha256,
    ConflictPolicy, DownloadControl, DownloadEvent, DownloadResult, DownloadSpec, MtdError, RateLimiter,
    RunOptions,
};
use output::{exit_code_for_json, format_bytes, format_rate, BatchJson, FileJson};
use std::collections::{HashMap, VecDeque};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

type ActiveFuture = BoxFuture<'static, (usize, DownloadResult, JoinHandle<()>)>;

#[tokio::main]
async fn main() {
    std::process::exit(real_main().await);
}

async fn real_main() -> i32 {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let wants_json = raw_args.iter().any(|value| value == "--json");
    let cli = match Cli::try_parse_from(std::env::args()) {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            if code != 0 && wants_json {
                let _ = error.print();
                emit_json(&FileJson::usage_error(
                    None,
                    error_info("usage", error.to_string().trim().to_owned()),
                ));
            } else {
                let _ = error.print();
            }
            return code;
        }
    };

    match execute(cli).await {
        Ok(code) => code,
        Err((url, error)) => {
            let json = FileJson::usage_error(url, error.info());
            emit_json(&json);
            eprintln!("error [{}]: {}", error.code, error.message);
            if let Some(hint) = &error.hint {
                eprintln!("hint: {hint}");
            }
            exit_code_for_json(&json)
        }
    }
}

fn error_info(code: &str, message: String) -> mtd_core::ErrorInfo {
    mtd_core::ErrorInfo { code: code.into(), message, hint: None }
}

fn emit_json<T: serde::Serialize>(value: &T) {
    match serde_json::to_string(value) {
        Ok(text) => println!("{text}"),
        Err(error) => eprintln!("error: could not encode JSON result: {error}"),
    }
}

struct Collected {
    urls: Vec<String>,
    raw_urls: Vec<String>,
    headers: Vec<(String, String)>,
    min_chunk_size: u64,
    rate: u64,
    sha256: Option<String>,
}

fn collect(cli: &Cli) -> Result<Collected, (Option<String>, MtdError)> {
    let mut raw_urls: Vec<String> = cli.urls.iter().map(|url| url.trim().to_owned()).collect();
    for file in &cli.urls_files {
        let bytes = std::fs::read(file).map_err(|error| {
            (None, MtdError::usage(format!("could not read --urls-file {}: {error}", file.display())))
        })?;
        let text = String::from_utf8(bytes)
            .map_err(|_| (None, MtdError::usage(format!("{} is not UTF-8", file.display()))))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        for line in text.lines() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                raw_urls.push(line.to_owned());
            }
        }
    }
    raw_urls.retain(|url| !url.is_empty());
    if raw_urls.is_empty() {
        return Err((
            None,
            MtdError::hinted("usage", "no URLs supplied", "pass a URL, use --urls-file, or run --help"),
        ));
    }
    let mut urls = Vec::with_capacity(raw_urls.len());
    for raw in &raw_urls {
        let url = normalize_url(raw).map_err(|error| (Some(raw.clone()), error))?;
        urls.push(url.to_string());
    }
    let headers = parse_headers(&cli.headers).map_err(|error| (None, error))?;
    let min_chunk_size = parse_size(&cli.min_chunk_size).map_err(|error| (None, error))?;
    if min_chunk_size == 0 {
        return Err((None, MtdError::usage("--min-chunk-size must be positive")));
    }
    let rate = parse_rate(&cli.limit_rate).map_err(|error| (None, error))?;
    let sha256 = validate_sha256(cli.sha256.as_deref()).map_err(|error| (None, error))?;
    if !cli.timeout.is_finite() || cli.timeout <= 0.0 {
        return Err((None, MtdError::usage("--timeout must be a positive finite number")));
    }
    if raw_urls.len() > 1 {
        if cli.output.is_some() {
            return Err((
                None,
                MtdError::usage("-o/--output is only valid for a single URL; use -d/--dir for batches"),
            ));
        }
        if cli.sha256.is_some() {
            return Err((None, MtdError::usage("--sha256 is only valid for a single URL")));
        }
        if cli.overwrite {
            return Err((
                None,
                MtdError::usage(
                    "--overwrite is only valid for a single URL; use --conflict overwrite for a batch",
                ),
            ));
        }
    }
    if (cli.clean || cli.dry_run) && raw_urls.len() != 1 {
        return Err((None, MtdError::usage("--clean and --dry-run require exactly one URL")));
    }
    if cli.overwrite && cli.conflict != ConflictArg::Error {
        return Err((None, MtdError::usage("--overwrite conflicts with --conflict")));
    }
    Ok(Collected { urls, raw_urls, headers, min_chunk_size, rate, sha256 })
}

fn parse_headers(lines: &[String]) -> Result<Vec<(String, String)>, MtdError> {
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| MtdError::usage(format!("malformed header {line:?}; expected 'Name: value'")))?;
        let name = name.trim();
        let value = value.trim();
        if name.is_empty()
            || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
        {
            return Err(MtdError::usage(format!("invalid header name in {line:?}")));
        }
        if value.bytes().any(|byte| byte < 0x20 && byte != b'\t' || byte == 0x7f) {
            return Err(MtdError::usage(format!("invalid control character in header {name:?}")));
        }
        headers.push((name.to_string(), value.to_string()));
    }
    Ok(headers)
}

fn current_directory() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        current_directory().join(path)
    }
}

fn looks_like_directory(raw: &Path) -> bool {
    let text = raw.to_string_lossy();
    raw.is_dir() || text.ends_with('/') || text.ends_with('\\')
}

fn target_directory(cli: &Cli) -> PathBuf {
    absolute(cli.dir.as_deref().unwrap_or_else(|| Path::new(".")))
}

fn conflict_for(cli: &Cli) -> ConflictPolicy {
    if cli.overwrite {
        return ConflictPolicy::Overwrite;
    }
    match cli.conflict {
        ConflictArg::Error => ConflictPolicy::Error,
        ConflictArg::Overwrite => ConflictPolicy::Overwrite,
        ConflictArg::Rename => ConflictPolicy::Rename,
        ConflictArg::Skip => ConflictPolicy::Skip,
    }
}

struct Job {
    index: usize,
    url: String,
    directory: PathBuf,
    file_name: Option<String>,
    connections: u32,
}

fn build_jobs(cli: &Cli, collected: &Collected) -> Result<Vec<Job>, (Option<String>, MtdError)> {
    let mut jobs = Vec::new();
    if collected.urls.len() == 1 {
        let mut directory = target_directory(cli);
        let mut file_name = None;
        if let Some(output) = &cli.output {
            let output = absolute(output);
            if looks_like_directory(&output) {
                directory = output;
            } else {
                directory = output.parent().map(Path::to_path_buf).unwrap_or_else(current_directory);
                file_name = Some(
                    output
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .ok_or_else(|| (None, MtdError::usage("--output has no file name")))?,
                );
            }
        }
        jobs.push(Job {
            index: 0,
            url: collected.urls[0].clone(),
            directory,
            file_name,
            connections: cli.connections,
        });
    } else {
        let directory = target_directory(cli);
        for (index, url) in collected.urls.iter().enumerate() {
            jobs.push(Job {
                index,
                url: url.clone(),
                directory: directory.clone(),
                file_name: None,
                connections: cli.connections,
            });
        }
    }
    Ok(jobs)
}

fn spec_for(cli: &Cli, job: &Job, collected: &Collected) -> DownloadSpec {
    let mut spec = DownloadSpec::new(job.url.clone(), job.directory.clone());
    spec.file_name = job.file_name.clone();
    spec.connections = job.connections;
    spec.adaptive = cli.adaptive;
    spec.min_chunk_size = collected.min_chunk_size;
    spec.no_range = cli.no_range;
    spec.timeout_secs = cli.timeout;
    spec.retries = cli.retries;
    spec.headers = collected.headers.clone();
    spec.user_agent = cli.user_agent.clone();
    spec.referer = cli.referer.clone();
    // The shared limiter below covers all URLs and all workers. A per-spec limiter
    // would double-throttle when both are non-zero.
    spec.limit_rate = 0;
    spec.expected_sha256 = collected.sha256.clone();
    spec.no_hash = cli.no_hash;
    spec.overwrite = cli.overwrite;
    spec.conflict = conflict_for(cli);
    spec.insecure = cli.insecure;
    spec.proxy = cli.proxy.clone();
    spec.no_lock = cli.no_lock;
    spec.dry_run = cli.dry_run;
    spec
}

fn clean_one(cli: &Cli, collected: &Collected) -> Result<(FileJson, i32), (Option<String>, MtdError)> {
    let (directory, explicit_name) = if let Some(output) = &cli.output {
        let output = absolute(output);
        if looks_like_directory(&output) {
            (output, None)
        } else {
            let name =
                output.file_name().ok_or_else(|| (None, MtdError::usage("--output has no file name")))?;
            (
                output.parent().map(Path::to_path_buf).unwrap_or_else(current_directory),
                Some(name.to_string_lossy().into_owned()),
            )
        }
    } else {
        (target_directory(cli), None)
    };
    let name = match explicit_name {
        Some(name) => name,
        None => derive_filename_for_url(&collected.urls[0])
            .map_err(|error| (Some(collected.raw_urls[0].clone()), error))?,
    };
    let target = directory.join(name);
    let started = Instant::now();
    let removed = clean_output(&target).map_err(|error| (Some(collected.urls[0].clone()), error))?;
    let result = FileJson {
        ok: true,
        status: "cleaned".into(),
        url: Some(collected.urls[0].clone()),
        final_url: Some(collected.urls[0].clone()),
        path: Some(target.display().to_string()),
        total_bytes: None,
        bytes: 0,
        sha256: None,
        connections: cli.connections,
        range_supported: None,
        resumed_from_bytes: 0,
        restarted: false,
        duration_seconds: (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        error: None,
        plan: None,
        removed,
        warnings: Vec::new(),
    };
    Ok((result, 0))
}

async fn execute(cli: Cli) -> Result<i32, (Option<String>, MtdError)> {
    let collected = collect(&cli)?;
    let batch = collected.urls.len() > 1;
    if cli.clean {
        let (result, _) = clean_one(&cli, &collected)?;
        if cli.json {
            emit_json(&result);
        } else {
            println!(
                "已清理 {} 的未完成文件，共删除 {} 项。",
                result.path.as_deref().unwrap_or("-"),
                result.removed.len()
            );
        }
        return Ok(0);
    }
    let jobs = build_jobs(&cli, &collected)?;
    let limiter = Arc::new(RateLimiter::new(collected.rate));
    let total = jobs.len();
    let connections: Vec<u32> = jobs.iter().map(|job| job.connections).collect();
    let started = Instant::now();
    let timed_out = run_jobs(&cli, jobs, &collected, limiter.clone(), batch).await;
    let (files, interrupted, first_failure) = timed_out;

    if batch {
        let succeeded = files.iter().filter(|file| file.ok).count();
        let skipped = files.iter().filter(|file| file.status == "skipped").count();
        let failed = files.len().saturating_sub(succeeded + skipped);
        let ok = failed == 0 && skipped == 0 && !interrupted;
        let envelope = BatchJson {
            ok,
            status: "batch",
            urls: total,
            succeeded,
            failed,
            skipped,
            duration_seconds: (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
            files,
        };
        if cli.json {
            emit_json(&envelope);
        } else {
            for (index, file) in envelope.files.iter().enumerate() {
                if file.ok {
                    println!("[{}/{}] 完成：{}", index + 1, total, file.path.as_deref().unwrap_or("-"));
                } else if let Some(error) = &file.error {
                    println!(
                        "[{}/{}] {} [{}]：{}",
                        index + 1,
                        total,
                        file.status,
                        error.code,
                        error.message
                    );
                }
            }
            println!(
                "批次结束：成功 {}，失败 {}，跳过 {}，耗时 {:.1}s",
                envelope.succeeded, envelope.failed, envelope.skipped, envelope.duration_seconds
            );
        }
        if ok {
            return Ok(0);
        }
        return Ok(if interrupted && first_failure == 0 { 130 } else { first_failure.max(1) });
    }

    let file = files.into_iter().next().unwrap_or_else(|| {
        FileJson::usage_error(Some(collected.urls[0].clone()), error_info("unexpected", "no result".into()))
    });
    let code = if file.ok {
        0
    } else if interrupted {
        130
    } else {
        exit_code_for_json(&file)
    };
    if cli.json {
        emit_json(&file);
    } else if file.ok {
        match file.status.as_str() {
            "already_exists" => println!("已存在，无需下载：{}", file.path.as_deref().unwrap_or("-")),
            "skipped" => println!("文件已存在，已跳过：{}", file.path.as_deref().unwrap_or("-")),
            "dry_run" => {
                if let Some(plan) = &file.plan {
                    println!("文件名：{}", plan.filename);
                    println!("保存到：{}", plan.path);
                    println!(
                        "大小：{}",
                        plan.total_bytes.map(format_bytes).unwrap_or_else(|| "未知".into())
                    );
                    println!("模式：{}，分段 {}，连接 {}", plan.mode, plan.segments, plan.connections);
                    println!("支持断点续传：{}", if plan.resumable { "是" } else { "否" });
                }
            }
            _ => println!(
                "下载完成：{}（{}）",
                file.path.as_deref().unwrap_or("-"),
                format_bytes(file.bytes)
            ),
        }
        if let Some(sha) = &file.sha256 {
            if !cli.quiet {
                println!("SHA-256: {sha}");
            }
        }
        for warning in &file.warnings {
            eprintln!("warning: {warning}");
        }
    } else if let Some(error) = &file.error {
        eprintln!("错误 [{}]：{}", error.code, error.message);
        if let Some(hint) = &error.hint {
            eprintln!("提示：{hint}");
        }
        if file.status == "interrupted" || error.code == "interrupted" {
            eprintln!("已保留未完成数据；重新运行同一命令即可续传。");
        }
    }
    let _ = connections;
    Ok(code)
}

async fn run_jobs(
    cli: &Cli,
    jobs: Vec<Job>,
    collected: &Collected,
    limiter: Arc<RateLimiter>,
    batch: bool,
) -> (Vec<FileJson>, bool, i32) {
    let options = RunOptions { shared_limiter: Some(limiter) };
    let total = jobs.len();
    let meta: Vec<(String, u32)> = jobs.iter().map(|job| (job.url.clone(), job.connections)).collect();
    let mode = cli.progress;
    let quiet = cli.quiet;
    let verbose = cli.verbose;
    let interval = match mode {
        ProgressMode::Never => None,
        ProgressMode::Always => Some(Duration::from_millis(500)),
        ProgressMode::Auto => {
            Some(Duration::from_millis(if std::io::stderr().is_terminal() { 500 } else { 2000 }))
        }
    };
    let mut pending: VecDeque<Job> = jobs.into_iter().collect();
    let mut active: FuturesUnordered<ActiveFuture> = FuturesUnordered::new();
    let mut controls: HashMap<usize, DownloadControl> = HashMap::new();
    let mut results: Vec<Option<FileJson>> = (0..total).map(|_| None).collect();
    let mut interrupted = false;
    let mut signal = std::pin::pin!(tokio::signal::ctrl_c());
    let mut stop_new = false;
    let mut first_failure = 0i32;

    loop {
        while !stop_new && !interrupted && active.len() < cli.jobs as usize {
            let Some(job) = pending.pop_front() else { break };
            let handle = mtd_core::spawn_download(spec_for(cli, &job, collected), options.clone());
            controls.insert(job.index, handle.control());
            let receiver = handle.subscribe();
            let label = if batch { format!("#{} ", job.index + 1) } else { String::new() };
            let filename = if let Some(name) = &job.file_name {
                name.clone()
            } else {
                derive_filename_for_url(&job.url).unwrap_or_else(|_| job.url.clone())
            };
            let monitor = spawn_progress(receiver, label, filename, interval, verbose);
            let index = job.index;
            active.push(
                async move {
                    let result = handle.wait().await;
                    (index, result, monitor)
                }
                .boxed(),
            );
        }
        if active.is_empty() {
            break;
        }
        tokio::select! {
            biased;
            _ = &mut signal, if !interrupted => {
                interrupted = true;
                for control in controls.values() {
                    control.pause();
                }
            }
            maybe = active.next() => {
                let Some((index, result, monitor)) = maybe else { break };
                controls.remove(&index);
                let _ = monitor.await;
                let file = FileJson::from_result(result, meta[index].1);
                if file.status == "interrupted" {
                    interrupted = true;
                }
                if !file.ok && file.status != "interrupted" && first_failure == 0 {
                    first_failure = exit_code_for_json(&file);
                }
                if !file.ok && cli.fail_fast {
                    stop_new = true;
                }
                results[index] = Some(file);
            }
        }
    }
    while let Some(job) = pending.pop_front() {
        if results[job.index].is_none() {
            results[job.index] = Some(skipped_result(&job, interrupted));
        }
    }
    for index in 0..total {
        if results[index].is_none() {
            results[index] = Some(FileJson::usage_error(
                Some(meta[index].0.clone()),
                error_info(
                    "skipped",
                    if interrupted {
                        "interrupted before this URL started".into()
                    } else {
                        "not started because an earlier URL failed".into()
                    },
                ),
            ));
            if let Some(file) = &mut results[index] {
                file.status = "skipped".into();
                file.connections = meta[index].1;
            }
        }
    }
    let files: Vec<FileJson> = results.into_iter().flatten().collect();
    let was_interrupted = interrupted
        && files.iter().all(|file| file.status == "skipped" || file.status == "interrupted" || !file.ok);
    (files, interrupted || was_interrupted, first_failure)
}

fn skipped_result(job: &Job, interrupted: bool) -> FileJson {
    let message = if interrupted {
        "not started: download was interrupted"
    } else {
        "not started because --fail-fast stopped the batch"
    };
    FileJson {
        ok: false,
        status: "skipped".into(),
        url: Some(job.url.clone()),
        final_url: None,
        path: None,
        total_bytes: None,
        bytes: 0,
        sha256: None,
        connections: job.connections,
        range_supported: None,
        resumed_from_bytes: 0,
        restarted: false,
        duration_seconds: 0.0,
        error: Some(error_info("skipped", message.into())),
        plan: None,
        removed: Vec::new(),
        warnings: Vec::new(),
    }
}

fn spawn_progress(
    mut receiver: tokio::sync::broadcast::Receiver<DownloadEvent>,
    label: String,
    filename: String,
    interval: Option<Duration>,
    verbose: bool,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last = Instant::now() - interval.unwrap_or(Duration::ZERO);
        loop {
            match receiver.recv().await {
                Ok(DownloadEvent::Progress { progress }) => {
                    let Some(interval) = interval else { continue };
                    if last.elapsed() < interval {
                        continue;
                    }
                    last = Instant::now();
                    let percent = progress
                        .total
                        .filter(|total| *total > 0)
                        .map(|total| format!("{:>5.1}%", progress.done as f64 * 100.0 / total as f64))
                        .unwrap_or_else(|| format!(" {}", format_bytes(progress.done)));
                    eprintln!(
                        "{label}{filename}  {percent}  {}  {}/{} conns",
                        format_rate(progress.speed_bps),
                        progress.active_connections,
                        progress.connections
                    );
                }
                Ok(DownloadEvent::Phase { phase }) if verbose => {
                    eprintln!("{label}{filename}  phase: {phase}");
                }
                Ok(DownloadEvent::Warning { message }) if verbose => {
                    eprintln!("{label}{filename}  warning: {message}");
                }
                Ok(DownloadEvent::Retry { attempt, delay_ms, message }) if verbose => {
                    eprintln!("{label}{filename}  retry #{attempt} in {delay_ms}ms: {message}");
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}
