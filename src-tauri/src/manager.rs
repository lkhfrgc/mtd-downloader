use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use mtd_core::{
    apply_conflict_policy, clean_output, normalize_url, probe, ConflictPolicy, DownloadEvent,
    DownloadHandle, DownloadResult, DownloadSpec, MtdError, RateLimiter, RunOptions,
};
use tauri::{AppHandle, Emitter};
use tauri_plugin_notification::NotificationExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::credentials::{self, parse_header_text};
use crate::models::{
    AddTasksRequest, ProbeView, Settings, TaskError, TaskProgress, TaskRecord, TaskStatus,
};
use crate::platform;
use crate::store::Store;

#[derive(Default)]
struct RuntimeState {
    records: Vec<TaskRecord>,
    controls: HashMap<String, CancellationToken>,
    last_progress_save: HashMap<String, Instant>,
    shutting_down: bool,
}

enum Outcome {
    Result(DownloadResult),
    Error(TaskError),
    Cancelled,
}

pub struct Manager {
    app: AppHandle,
    store: Mutex<Store>,
    settings: RwLock<Settings>,
    runtime: Mutex<RuntimeState>,
    limiter: Arc<RateLimiter>,
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn error_from_core(error: MtdError) -> TaskError {
    TaskError {
        code: error.code,
        message: error.message,
        hint: error.hint,
    }
}

fn error_from_info(error: mtd_core::ErrorInfo) -> TaskError {
    TaskError {
        code: error.code,
        message: error.message,
        hint: error.hint,
    }
}

fn data_dir() -> PathBuf {
    // Share one application-data root with the engine's lock registry so every
    // component follows the same `MTD_DATA_DIR` override (portable/tests too).
    mtd_core::data_root()
}

impl Manager {
    /// Loads settings and tasks, repairs interrupted states, then starts the queue.
    pub fn bootstrap(app: AppHandle) -> Result<Arc<Self>, String> {
        let directory = data_dir();
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("无法创建应用数据目录：{error}"))?;
        let store = Store::open(&directory.join("mtd.sqlite3"))?;
        let mut settings = store
            .load_settings()?
            .unwrap_or_default()
            .normalized()
            .unwrap_or_default();
        if settings.download_dir.trim().is_empty() {
            settings = Settings::default();
        }

        let mut records = store.load_tasks()?;
        let changed_at = now();
        for record in &mut records {
            let was_running = record.status.is_active();
            let was_queued = record.status == TaskStatus::Queued;
            record.active_connections = 0;
            record.speed_bps = 0;
            if was_running {
                // A previous process ended without a graceful pause. Nothing is
                // written until a new worker acquires the OS lock and revalidates.
                record.status = if settings.auto_resume {
                    TaskStatus::Queued
                } else {
                    TaskStatus::Paused
                };
                record.updated_at = changed_at.clone();
                let _ = store.save_task(record);
            } else if was_queued && !settings.auto_resume {
                // Respect "do not start downloads when MTD opens" for tasks
                // that had been queued behind the old concurrency limit too.
                record.status = TaskStatus::Paused;
                record.updated_at = changed_at.clone();
                let _ = store.save_task(record);
            }
        }

        let limiter = Arc::new(RateLimiter::new(settings.global_rate_limit));
        let manager = Arc::new(Self {
            app,
            store: Mutex::new(store),
            settings: RwLock::new(settings),
            runtime: Mutex::new(RuntimeState {
                records,
                ..RuntimeState::default()
            }),
            limiter,
        });
        manager.schedule();
        Ok(manager)
    }

    pub fn current_settings(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn is_shutting_down(&self) -> bool {
        lock(&self.runtime).shutting_down
    }

    pub fn mark_shutting_down(&self) {
        lock(&self.runtime).shutting_down = true;
    }

    fn persist_best_effort(&self, record: &TaskRecord) {
        if let Err(error) = lock(&self.store).save_task(record) {
            eprintln!("mtd: {error}");
        }
    }

    fn emit_update(&self, record: &TaskRecord) {
        let _ = self.app.emit("task-updated", record);
    }

    fn emit_removed(&self, id: &str) {
        let _ = self.app.emit("task-removed", &serde_json::json!({ "id": id }));
    }

    fn emit_toast(&self, message: impl Into<String>) {
        let _ = self
            .app
            .emit("app-toast", &serde_json::json!({ "message": message.into() }));
    }

    pub fn list_tasks(&self) -> Vec<TaskRecord> {
        let mut records = lock(&self.runtime).records.clone();
        records.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        records
    }

    pub fn get_settings(&self) -> Settings {
        self.current_settings()
    }

    pub fn update_settings(self: &Arc<Self>, incoming: Settings) -> Result<Settings, String> {
        let settings = incoming.normalized()?;
        lock(&self.store).save_settings(&settings)?;
        {
            let mut guard = self
                .settings
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = settings.clone();
        }
        self.limiter.set_rate(settings.global_rate_limit);
        self.schedule();
        Ok(settings)
    }

    /// Adds validated tasks without blocking the caller. Network work starts
    /// only after the persistent record exists.
    pub fn add_tasks(self: &Arc<Self>, request: AddTasksRequest) -> Result<Vec<TaskRecord>, String> {
        if request.urls.is_empty() {
            return Err("请至少输入一个 http:// 或 https:// 链接。".into());
        }
        if request.urls.len() > 200 {
            return Err("一次最多添加 200 个链接。".into());
        }
        let directory_text = request.directory.trim();
        if directory_text.is_empty() {
            return Err("请选择保存目录。".into());
        }
        let directory = std::path::absolute(Path::new(directory_text))
            .map_err(|error| format!("保存目录无效：{error}"))?;
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("无法创建保存目录“{}”：{error}", directory.display()))?;

        let settings = self.current_settings();
        let connections = request
            .connections
            .unwrap_or(settings.default_connections);
        if !(1..=32).contains(&connections) {
            return Err("连接数必须在 1 到 32 之间。".into());
        }
        let adaptive = request.adaptive.unwrap_or(settings.adaptive);
        let limit_rate = request.limit_rate.unwrap_or(0);
        if limit_rate > 1024 * 1024 * 1024 * 1024 {
            return Err("限速数值过大，请使用更小的值。".into());
        }
        let requested_overwrite = request.overwrite.unwrap_or(false);
        let conflict = request.conflict.unwrap_or(if requested_overwrite {
            ConflictPolicy::Overwrite
        } else {
            settings.default_conflict
        });
        let overwrite = request.overwrite.unwrap_or(conflict == ConflictPolicy::Overwrite)
            || conflict == ConflictPolicy::Overwrite;
        let headers = parse_header_text(request.headers.as_deref().unwrap_or(""))?;
        let mut expected_sha = request
            .sha256
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        if expected_sha.is_empty() {
            expected_sha.clear();
        } else {
            if request.urls.len() != 1 {
                return Err("SHA-256 校验值只能用于单个链接。".into());
            }
            mtd_core::validate_sha256(Some(expected_sha.as_str())).map_err(|error| error.message)?;
        }

        let mut urls = Vec::new();
        for raw in &request.urls {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = normalize_url(trimmed).map_err(|error| {
                format!("链接无法识别：{}\n{}", trimmed, error.message)
            })?;
            urls.push(normalized);
        }
        if urls.is_empty() {
            return Err("请至少输入一个有效的 http:// 或 https:// 链接。".into());
        }

        let directory_string = directory.to_string_lossy().into_owned();
        let timestamp = now();
        let mut added = Vec::with_capacity(urls.len());
        for url in urls {
            let url_text = url.to_string();
            let name = mtd_core::derive_filename_for_url(&url_text)
                .map_err(|error| format!("无法从链接推导文件名：{}", error.message))?;
            added.push(TaskRecord {
                id: Uuid::new_v4().to_string(),
                url: url_text,
                name,
                directory: directory_string.clone(),
                path: None,
                file_name: None,
                status: TaskStatus::Queued,
                bytes: 0,
                total_bytes: None,
                speed_bps: 0,
                connections,
                active_connections: 0,
                adaptive,
                limit_rate,
                overwrite,
                conflict,
                has_headers: !headers.is_empty(),
                sha256: if expected_sha.is_empty() {
                    None
                } else {
                    Some(expected_sha.clone())
                },
                error: None,
                created_at: timestamp.clone(),
                updated_at: timestamp.clone(),
                completed_at: None,
                resumed_from_bytes: 0,
            });
        }

        // Secrets go to the OS vault, never to SQLite or the WebView.
        let mut credentials_saved: Vec<String> = Vec::new();
        if !headers.is_empty() {
            for record in &added {
                if let Err(error) = credentials::save_headers(&record.id, &headers) {
                    for id in &credentials_saved {
                        credentials::delete_headers(id);
                    }
                    return Err(error);
                }
                credentials_saved.push(record.id.clone());
            }
        }

        let mut stored: Vec<String> = Vec::new();
        {
            let store = lock(&self.store);
            for record in &added {
                if let Err(error) = store.save_task(record) {
                    for id in &stored {
                        let _ = store.delete_task(id);
                    }
                    drop(store);
                    for id in &credentials_saved {
                        credentials::delete_headers(id);
                    }
                    return Err(error);
                }
                stored.push(record.id.clone());
            }
        }
        lock(&self.runtime).records.extend(added.iter().cloned());
        self.schedule();
        Ok(added)
    }

    /// Starts queued records until the configured concurrency is reached.
    /// The tokens are reserved while the state lock is held, so a worker can
    /// never be started twice.
    pub fn schedule(self: &Arc<Self>) {
        let max = self.current_settings().max_concurrent as usize;
        let mut starts: Vec<TaskRecord> = Vec::new();
        {
            let mut runtime = lock(&self.runtime);
            if runtime.shutting_down || runtime.controls.len() >= max {
                return;
            }
            let free = max - runtime.controls.len();
            let mut candidates: Vec<(usize, String, String)> = runtime
                .records
                .iter()
                .enumerate()
                .filter(|(_, record)| {
                    record.status == TaskStatus::Queued
                        && !runtime.controls.contains_key(&record.id)
                })
                .map(|(index, record)| {
                    (index, record.id.clone(), record.created_at.clone())
                })
                .collect();
            candidates.sort_by(|a, b| a.2.cmp(&b.2));
            for (index, id, _) in candidates.into_iter().take(free) {
                let token = CancellationToken::new();
                runtime.controls.insert(id, token);
                let record = &mut runtime.records[index];
                record.status = TaskStatus::Downloading;
                record.speed_bps = 0;
                record.active_connections = 0;
                record.error = None;
                record.updated_at = now();
                let snapshot = record.clone();
                self.persist_best_effort(&snapshot);
                starts.push(snapshot);
            }
        }
        for record in &starts {
            self.emit_update(record);
        }
        for record in starts {
            let manager = self.clone();
            let id = record.id;
            // `schedule` is called from synchronous Tauri commands as well as
            // from Tokio tasks. `tokio::spawn` panics on the command thread
            // (which is not a Tokio worker); Tauri's runtime accepts starts
            // from both contexts.
            tauri::async_runtime::spawn(async move {
                manager.run_task(id).await;
            });
        }
    }

    fn spec_for(
        &self,
        record: &TaskRecord,
        headers: Vec<(String, String)>,
        file_name: Option<String>,
    ) -> DownloadSpec {
        let mut spec = DownloadSpec::new(record.url.clone(), PathBuf::from(&record.directory));
        spec.file_name = file_name;
        spec.connections = record.connections;
        spec.adaptive = record.adaptive;
        spec.limit_rate = record.limit_rate;
        spec.headers = headers;
        spec.overwrite = record.overwrite;
        spec.conflict = record.conflict;
        spec.expected_sha256 = record.sha256.clone();
        spec
    }

    async fn run_task(self: Arc<Self>, id: String) {
        let Some((record, token)) = (|| {
            let runtime = lock(&self.runtime);
            let record = runtime.records.iter().find(|task| task.id == id)?.clone();
            let token = runtime.controls.get(&id)?.clone();
            Some((record, token))
        })() else {
            return;
        };

        let headers = if record.has_headers {
            match credentials::load_headers(&id) {
                Ok(Some(headers)) => headers,
                Ok(None) => {
                    self.finish_task(
                        &id,
                        Outcome::Error(
                            TaskError::new(
                                "credential_missing",
                                "找不到这个任务保存的请求头，无法继续下载。",
                            )
                            .with_hint("移除该任务后重新添加，并在“请求头”中重新填写。"),
                        ),
                    );
                    return;
                }
                Err(message) => {
                    self.finish_task(
                        &id,
                        Outcome::Error(TaskError::new("credential_error", message)),
                    );
                    return;
                }
            }
        } else {
            Vec::new()
        };

        let spec = self.spec_for(&record, headers.clone(), record.file_name.clone());
        if token.is_cancelled() {
            self.finish_task(&id, Outcome::Cancelled);
            return;
        }
        let probe_result = tokio::select! {
            biased;
            _ = token.cancelled() => {
                self.finish_task(&id, Outcome::Cancelled);
                return;
            }
            result = probe(&spec) => result,
        };
        let probe = match probe_result {
            Ok(probe) => probe,
            Err(error) => {
                if token.is_cancelled() {
                    self.finish_task(&id, Outcome::Cancelled);
                } else {
                    self.finish_task(&id, Outcome::Error(error_from_core(error)));
                }
                return;
            }
        };
        if token.is_cancelled() {
            self.finish_task(&id, Outcome::Cancelled);
            return;
        }

        let prepared = {
            let mut runtime = lock(&self.runtime);
            let Some(record) = runtime.records.iter_mut().find(|task| task.id == id) else {
                runtime.controls.remove(&id);
                return;
            };
            if record.file_name.is_none() {
                let mut path = PathBuf::from(&record.directory).join(&probe.filename);
                if record.conflict == ConflictPolicy::Rename {
                    path = apply_conflict_policy(&path, ConflictPolicy::Rename);
                }
                let actual_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&probe.filename)
                    .to_string();
                record.name = actual_name.clone();
                record.file_name = Some(actual_name);
                record.path = Some(path.to_string_lossy().into_owned());
            }
            record.total_bytes = probe.total_size.or(record.total_bytes);
            record.updated_at = now();
            record.error = None;
            let snapshot = record.clone();
            self.persist_best_effort(&snapshot);
            snapshot
        };
        self.emit_update(&prepared);

        let Some(file_name) = prepared.file_name.clone() else {
            self.finish_task(
                &id,
                Outcome::Error(TaskError::new("no_filename", "服务器没有返回可用的文件名。")),
            );
            return;
        };
        let mut run_spec = self.spec_for(&prepared, headers, Some(file_name));
        run_spec.expected_sha256 = prepared.sha256.clone();

        let (handle, mut receiver) = DownloadHandle::create(
            run_spec,
            RunOptions {
                shared_limiter: Some(self.limiter.clone()),
            },
            token.clone(),
        );
        let manager = self.clone();
        let event_id = id.clone();
        let forward = tokio::spawn(async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => manager.on_engine_event(&event_id, event),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let result = handle.wait().await;
        let _ = forward.await;
        let outcome = if result.ok {
            Outcome::Result(result)
        } else if result.status == "paused"
            || result
                .error
                .as_ref()
                .is_some_and(|error| error.code == "interrupted")
        {
            Outcome::Result(result)
        } else {
            Outcome::Result(result)
        };
        self.finish_task(&id, outcome);
    }

    fn on_engine_event(&self, id: &str, event: DownloadEvent) {
        match event {
            DownloadEvent::Progress { progress } => {
                let mut due = false;
                let (update, snapshot) = {
                    let mut runtime = lock(&self.runtime);
                    due = runtime
                        .last_progress_save
                        .get(id)
                        .is_none_or(|last| last.elapsed() >= Duration::from_secs(2));
                    let Some(record) =
                        runtime.records.iter_mut().find(|task| task.id == id)
                    else {
                        return;
                    };
                    if !matches!(
                        record.status,
                        TaskStatus::Downloading
                            | TaskStatus::Pausing
                            | TaskStatus::Verifying
                            | TaskStatus::Finalizing
                    ) {
                        return;
                    }
                    // Progress must be allowed to move backwards after an
                    // automatic fresh restart (server content changed).
                    record.bytes = progress.done;
                    if let Some(total) = progress.total {
                        record.total_bytes = Some(total);
                    }
                    record.speed_bps = progress.speed_bps;
                    if progress.connections > 0 {
                        record.connections = progress.connections;
                    }
                    record.active_connections = progress.active_connections;
                    record.updated_at = now();
                    let update = TaskProgress {
                        id: id.to_string(),
                        bytes: record.bytes,
                        total_bytes: record.total_bytes,
                        speed_bps: record.speed_bps,
                        active_connections: record.active_connections,
                        connections: record.connections,
                    };
                    let snapshot = if due { Some(record.clone()) } else { None };
                    (update, snapshot)
                };
                if due {
                    lock(&self.runtime)
                        .last_progress_save
                        .insert(id.to_string(), Instant::now());
                }
                let _ = self.app.emit("task-progress", update);
                if let Some(snapshot) = snapshot {
                    self.persist_best_effort(&snapshot);
                }
            }
            DownloadEvent::Phase { phase } => {
                let new_status = match phase.as_str() {
                    "verifying" => Some(TaskStatus::Verifying),
                    "finalizing" => Some(TaskStatus::Finalizing),
                    "downloading" => Some(TaskStatus::Downloading),
                    _ => None,
                };
                let Some(new_status) = new_status else {
                    return;
                };
                let snapshot = {
                    let mut runtime = lock(&self.runtime);
                    let Some(record) =
                        runtime.records.iter_mut().find(|task| task.id == id)
                    else {
                        return;
                    };
                    if !matches!(
                        record.status,
                        TaskStatus::Downloading
                            | TaskStatus::Pausing
                            | TaskStatus::Verifying
                            | TaskStatus::Finalizing
                    ) {
                        return;
                    }
                    if record.status == TaskStatus::Pausing
                        && new_status == TaskStatus::Downloading
                    {
                        return;
                    }
                    if record.status == new_status {
                        return;
                    }
                    record.status = new_status;
                    record.updated_at = now();
                    let snapshot = record.clone();
                    self.persist_best_effort(&snapshot);
                    snapshot
                };
                self.emit_update(&snapshot);
            }
            DownloadEvent::Warning { message } => {
                eprintln!("mtd warning: {message}");
            }
            DownloadEvent::Retry {
                attempt,
                delay_ms,
                message,
            } => {
                eprintln!("mtd retry #{attempt} in {delay_ms} ms: {message}");
            }
        }
    }

    fn finish_task(self: &Arc<Self>, id: &str, outcome: Outcome) {
        let mut completed_snapshot: Option<TaskRecord> = None;
        let mut changed = false;
        let mut persist_error: Option<String> = None;
        {
            let mut runtime = lock(&self.runtime);
            let shutting_down = runtime.shutting_down;
            runtime.controls.remove(id);
            runtime.last_progress_save.remove(id);
            if let Some(record) = runtime.records.iter_mut().find(|task| task.id == id) {
                match outcome {
                    Outcome::Result(result) => {
                        if let Some(path) = result.path.as_deref() {
                            record.path = Some(path.to_string());
                            record.file_name = Path::new(path)
                                .file_name()
                                .and_then(|name| name.to_str())
                                .map(str::to_string)
                                .or_else(|| record.file_name.clone());
                            if let Some(name) = &record.file_name {
                                record.name = name.clone();
                            }
                        }
                        record.bytes = result.bytes;
                        record.total_bytes = result.total_bytes.or(record.total_bytes);
                        record.sha256 = result.sha256.clone().or(record.sha256.clone());
                        record.resumed_from_bytes = result.resumed_from_bytes;
                        record.speed_bps = 0;
                        record.active_connections = 0;
                        record.updated_at = now();
                        let paused = result.status == "paused"
                            || result
                                .error
                                .as_ref()
                                .is_some_and(|error| error.code == "interrupted");
                        if result.ok {
                            record.status = TaskStatus::Completed;
                            record.completed_at = Some(record.updated_at.clone());
                            record.error = None;
                        } else if paused {
                            // A graceful shutdown interrupted this worker. Keep
                            // its checkpoint; on next launch this becomes Queued
                            // when auto-resume is enabled, Paused otherwise.
                            record.status = if shutting_down {
                                TaskStatus::Queued
                            } else {
                                TaskStatus::Paused
                            };
                            record.error = None;
                        } else {
                            record.status = TaskStatus::Failed;
                            record.error = Some(
                                result
                                    .error
                                    .map(error_from_info)
                                    .unwrap_or_else(|| {
                                        TaskError::new("download_failed", "下载失败，请重试。")
                                    }),
                            );
                        }
                    }
                    Outcome::Error(error) => {
                        record.status = TaskStatus::Failed;
                        record.error = Some(error);
                        record.speed_bps = 0;
                        record.active_connections = 0;
                        record.updated_at = now();
                    }
                    Outcome::Cancelled => {
                        record.status = if shutting_down {
                            TaskStatus::Queued
                        } else {
                            TaskStatus::Paused
                        };
                        record.error = None;
                        record.speed_bps = 0;
                        record.active_connections = 0;
                        record.updated_at = now();
                    }
                }
                if record.status == TaskStatus::Completed {
                    completed_snapshot = Some(record.clone());
                }
                if let Err(error) = lock(&self.store).save_task(record) {
                    persist_error = Some(error);
                }
                changed = true;
            }
        }
        if !changed {
            self.schedule();
            return;
        }
        let snapshot = {
            let runtime = lock(&self.runtime);
            runtime.records.iter().find(|task| task.id == id).cloned()
        };
        if let Some(snapshot) = snapshot {
            self.emit_update(&snapshot);
            if snapshot.status == TaskStatus::Completed {
                credentials::delete_headers(id);
            }
            if let Some(error) = persist_error {
                self.emit_toast(format!("任务状态未能保存：{error}"));
            }
        }
        if let Some(record) = completed_snapshot {
            let settings = self.current_settings();
            if settings.notifications {
                let body = match &record.path {
                    Some(path) => format!("{} 已保存到 {}", record.name, path),
                    None => format!("{} 已下载完成", record.name),
                };
                if let Err(error) = self
                    .app
                    .notification()
                    .builder()
                    .title("下载完成")
                    .body(body)
                    .show()
                {
                    eprintln!("mtd: completion notification failed: {error}");
                }
            }
        }
        self.schedule();
    }

    pub fn pause_task(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let snapshot = {
            let mut runtime = lock(&self.runtime);
            let token = runtime.controls.get(id).cloned();
            let Some(record) = runtime.records.iter_mut().find(|task| task.id == id) else {
                return Err("任务不存在或已被移除。".into());
            };
            match record.status {
                TaskStatus::Paused | TaskStatus::Pausing => return Ok(()),
                TaskStatus::Queued => {
                    record.status = TaskStatus::Paused;
                }
                TaskStatus::Downloading
                | TaskStatus::Verifying
                | TaskStatus::Finalizing => {
                    if let Some(token) = token {
                        token.cancel();
                        record.status = TaskStatus::Pausing;
                    } else {
                        record.status = TaskStatus::Paused;
                    }
                }
                TaskStatus::Completed | TaskStatus::Failed => {
                    return Err("只有排队中或正在进行中的任务可以暂停。".into());
                }
            }
            record.speed_bps = 0;
            record.active_connections = 0;
            record.updated_at = now();
            record.clone()
        };
        self.persist_best_effort(&snapshot);
        self.emit_update(&snapshot);
        self.schedule();
        Ok(())
    }

    pub fn resume_task(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let snapshot = {
            let mut runtime = lock(&self.runtime);
            if runtime.controls.contains_key(id) {
                return Err("任务仍在收尾，请稍候再继续。".into());
            }
            let Some(record) = runtime.records.iter_mut().find(|task| task.id == id) else {
                return Err("任务不存在或已被移除。".into());
            };
            match record.status {
                TaskStatus::Paused | TaskStatus::Failed => {
                    record.status = TaskStatus::Queued;
                    record.error = None;
                    record.speed_bps = 0;
                    record.active_connections = 0;
                    record.updated_at = now();
                }
                TaskStatus::Queued => return Ok(()),
                _ => return Err("只有已暂停或失败的任务可以继续。".into()),
            }
            record.clone()
        };
        self.persist_best_effort(&snapshot);
        self.emit_update(&snapshot);
        self.schedule();
        Ok(())
    }

    pub fn pause_all(&self) -> Result<(), String> {
        let snapshots: Vec<TaskRecord> = {
            let mut runtime = lock(&self.runtime);
            let mut changed = Vec::new();
            let controls = runtime.controls.clone();
            for record in &mut runtime.records {
                let token = controls.get(&record.id).cloned();
                let next = match record.status {
                    TaskStatus::Queued => Some(TaskStatus::Paused),
                    TaskStatus::Downloading
                    | TaskStatus::Verifying
                    | TaskStatus::Finalizing => {
                        if let Some(token) = token {
                            token.cancel();
                            Some(TaskStatus::Pausing)
                        } else {
                            Some(TaskStatus::Paused)
                        }
                    }
                    _ => None,
                };
                if let Some(status) = next {
                    record.status = status;
                    record.speed_bps = 0;
                    record.active_connections = 0;
                    record.updated_at = now();
                    changed.push(record.clone());
                }
            }
            changed
        };
        for record in &snapshots {
            self.persist_best_effort(record);
            self.emit_update(record);
        }
        Ok(())
    }

    pub fn resume_all(self: &Arc<Self>) -> Result<(), String> {
        let snapshots: Vec<TaskRecord> = {
            let mut runtime = lock(&self.runtime);
            let mut changed = Vec::new();
            let active_ids: HashSet<String> = runtime.controls.keys().cloned().collect();
            for record in &mut runtime.records {
                if matches!(record.status, TaskStatus::Paused | TaskStatus::Failed)
                    && !active_ids.contains(&record.id)
                {
                    record.status = TaskStatus::Queued;
                    record.error = None;
                    record.speed_bps = 0;
                    record.active_connections = 0;
                    record.updated_at = now();
                    changed.push(record.clone());
                }
            }
            changed
        };
        for record in &snapshots {
            self.persist_best_effort(record);
            self.emit_update(record);
        }
        self.schedule();
        Ok(())
    }

    pub async fn remove_task(
        self: &Arc<Self>,
        id: &str,
        delete_partial: bool,
    ) -> Result<bool, String> {
        let active = {
            let runtime = lock(&self.runtime);
            if !runtime.records.iter().any(|task| task.id == id) {
                return Ok(false);
            }
            runtime.controls.contains_key(id)
        };
        if active {
            let _ = self.pause_task(id);
            for _ in 0..320 {
                if !lock(&self.runtime).controls.contains_key(id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            if lock(&self.runtime).controls.contains_key(id) {
                return Err("任务仍在收尾，请稍后再移除。".into());
            }
        }

        let target = {
            let runtime = lock(&self.runtime);
            let Some(record) = runtime.records.iter().find(|task| task.id == id) else {
                return Ok(false);
            };
            (
                record.status.clone(),
                record.expected_path(),
            )
        };
        let mut removed_partial = false;
        if delete_partial && target.0 != TaskStatus::Completed {
            if let Some(path) = &target.1 {
                let removed = clean_output(path).map_err(|error| {
                    format!("无法清理未完成文件：{}", error.message)
                })?;
                removed_partial = !removed.is_empty();
            }
        }

        let removed_record = {
            let mut runtime = lock(&self.runtime);
            if runtime.controls.contains_key(id) {
                return Err("任务仍在收尾，请稍后再移除。".into());
            }
            let position = runtime.records.iter().position(|task| task.id == id);
            position.map(|index| runtime.records.remove(index))
        };
        if removed_record.is_none() {
            return Ok(removed_partial);
        }
        if let Err(error) = lock(&self.store).delete_task(id) {
            // Put the record back so the UI and the database do not silently diverge.
            if let Some(record) = removed_record {
                let mut runtime = lock(&self.runtime);
                runtime.records.push(record);
            }
            return Err(error);
        }
        credentials::delete_headers(id);
        self.emit_removed(id);
        self.schedule();
        Ok(removed_partial)
    }

    pub fn clear_completed(&self) -> Result<usize, String> {
        let removed: Vec<TaskRecord> = {
            let mut runtime = lock(&self.runtime);
            let (completed, remaining): (Vec<_>, Vec<_>) = runtime
                .records
                .drain(..)
                .partition(|record| record.status == TaskStatus::Completed);
            runtime.records = remaining;
            completed
        };
        let store = lock(&self.store);
        for record in &removed {
            if let Err(error) = store.delete_task(&record.id) {
                eprintln!("mtd: could not delete completed task {}: {error}", record.id);
            }
        }
        drop(store);
        for record in &removed {
            credentials::delete_headers(&record.id);
            self.emit_removed(&record.id);
        }
        Ok(removed.len())
    }

    pub fn open_task(&self, id: &str) -> Result<(), String> {
        let record = lock(&self.runtime)
            .records
            .iter()
            .find(|task| task.id == id)
            .cloned()
            .ok_or_else(|| "任务不存在或已被移除。".to_string())?;
        platform::open_task(&record)
    }

    pub fn reveal_task(&self, id: &str) -> Result<(), String> {
        let record = lock(&self.runtime)
            .records
            .iter()
            .find(|task| task.id == id)
            .cloned()
            .ok_or_else(|| "任务不存在或已被移除。".to_string())?;
        platform::reveal_task(&record)
    }

    pub fn open_directory(&self, path: &str) -> Result<(), String> {
        let path = Path::new(path);
        if !path.is_dir() {
            std::fs::create_dir_all(path)
                .map_err(|error| format!("无法创建或打开目录：{error}"))?;
        }
        platform::open_path(path)
    }

    pub async fn probe_url(&self, raw_url: &str) -> Result<ProbeView, String> {
        let url = normalize_url(raw_url.trim())
            .map_err(|error| format!("{}\n{}", error.message, error.hint.unwrap_or_default()))?;
        let directory = PathBuf::from(self.current_settings().download_dir);
        let spec = DownloadSpec::new(url, directory);
        let result = probe(&spec).await.map_err(|error| {
            match error.hint {
                Some(hint) if !hint.is_empty() => format!("{}\n{}", error.message, hint),
                _ => error.message,
            }
        })?;
        Ok(ProbeView {
            url: result.url,
            final_url: result.final_url,
            filename: result.filename,
            total_size: result.total_size,
            supports_range: result.supports_range,
            warnings: result.warnings,
        })
    }

    /// Tell active workers to stop and wait briefly for their final checkpoints.
    /// This is used by the tray Quit action and the window close handler.
    pub async fn shutdown_gracefully(&self) {
        self.mark_shutting_down();
        let tokens: Vec<CancellationToken> = {
            let runtime = lock(&self.runtime);
            runtime.controls.values().cloned().collect()
        };
        for token in &tokens {
            token.cancel();
        }
        for _ in 0..240 {
            if lock(&self.runtime).controls.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}
