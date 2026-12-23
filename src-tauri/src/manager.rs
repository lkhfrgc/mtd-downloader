use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, Timelike, Utc};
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
    AddTasksRequest, Category, ProbeView, Queue, Settings, TaskError, TaskProgress, TaskRecord, TaskStatus,
    DEFAULT_QUEUE_ID,
};
use crate::platform;
use crate::scheduling;
use crate::store::Store;

#[derive(Default)]
struct RuntimeState {
    records: Vec<TaskRecord>,
    controls: HashMap<String, CancellationToken>,
    last_progress_save: HashMap<String, Instant>,
    queues: Vec<Queue>,
    categories: Vec<Category>,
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
    TaskError { code: error.code, message: error.message, hint: error.hint }
}

fn error_from_info(error: mtd_core::ErrorInfo) -> TaskError {
    TaskError { code: error.code, message: error.message, hint: error.hint }
}

fn data_dir() -> PathBuf {
    // Share one application-data root with the engine's lock registry so every
    // component follows the same `MTD_DATA_DIR` override (portable/tests too).
    mtd_core::data_root()
}

fn category_seeds(download_dir: &str) -> Vec<Category> {
    let base = PathBuf::from(download_dir);
    [
        ("video", "视频", "视频", "mp4,mkv,avi,mov,wmv,webm,flv,m4v,mpg,mpeg,ts"),
        ("audio", "音频", "音频", "mp3,flac,wav,aac,ogg,m4a,opus,wma"),
        ("document", "文档", "文档", "pdf,doc,docx,xls,xlsx,ppt,pptx,txt,epub,mobi,rtf,csv"),
        ("archive", "压缩包", "压缩包", "zip,rar,7z,tar,gz,bz2,xz,iso"),
        ("program", "程序", "程序", "exe,msi,msix,appx,apk,dmg,pkg,deb,rpm"),
        ("image", "图片", "图片", "jpg,jpeg,png,gif,webp,bmp,svg,tiff,heic"),
    ]
    .into_iter()
    .map(|(id, name, folder, extensions)| Category {
        id: id.to_string(),
        name: name.to_string(),
        directory: base.join(folder).to_string_lossy().into_owned(),
        extensions: extensions.split(',').map(str::to_string).collect(),
    })
    .collect()
}

fn timestamp_after(seconds: u64) -> String {
    (Utc::now() + chrono::Duration::seconds(seconds.min(i64::MAX as u64) as i64))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn retry_is_due(retry_at: Option<&str>) -> bool {
    match retry_at {
        None => true,
        Some(value) => chrono::DateTime::parse_from_rfc3339(value)
            .map(|at| at.with_timezone(&Utc) <= Utc::now())
            .unwrap_or(true),
    }
}

fn apply_failure(record: &mut TaskRecord, error: TaskError, settings: &Settings) {
    let will_retry = settings.retry_enabled
        && scheduling::is_retryable(&error)
        && record.attempts < settings.retry_max_attempts;
    if will_retry {
        record.attempts = record.attempts.saturating_add(1);
        record.retry_at = Some(timestamp_after(scheduling::retry_delay_seconds(
            settings.retry_base_delay_secs,
            record.attempts,
        )));
        record.status = TaskStatus::Queued;
    } else {
        record.retry_at = None;
        record.status = TaskStatus::Failed;
    }
    record.error = Some(error);
    record.speed_bps = 0;
    record.active_connections = 0;
    record.pause_reason = None;
    record.updated_at = now();
}

impl Manager {
    /// Loads settings and tasks, repairs interrupted states, then starts the queue.
    pub fn bootstrap(app: AppHandle) -> Result<Arc<Self>, String> {
        let directory = data_dir();
        std::fs::create_dir_all(&directory).map_err(|error| format!("无法创建应用数据目录：{error}"))?;
        let store = Store::open(&directory.join("mtd.sqlite3"))?;
        let stored_settings = store.load_settings()?;
        let first_run = stored_settings.is_none();
        let mut settings = stored_settings.unwrap_or_default().normalized().unwrap_or_default();
        if settings.download_dir.trim().is_empty() {
            settings = Settings::default();
        }
        if first_run {
            // New installs get convenient, discoverable defaults. Existing
            // settings keep their old behaviour because the new booleans
            // deserialize as false for missing JSON fields.
            settings.auto_sort = true;
            settings.clipboard_watch = true;
            let _ = store.save_settings(&settings);
        }

        let mut queues = store.load_queues()?;
        if queues.is_empty() {
            let queue = Queue { concurrency: settings.max_concurrent, ..Queue::default() };
            store.save_queue(&queue)?;
            queues.push(queue);
        }
        let mut categories = store.load_categories()?;
        if categories.is_empty() {
            categories = category_seeds(&settings.download_dir);
            for (index, category) in categories.iter().enumerate() {
                store.save_category(category, index as i64)?;
            }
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
                record.status = if settings.auto_resume { TaskStatus::Queued } else { TaskStatus::Paused };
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
            runtime: Mutex::new(RuntimeState { records, queues, categories, ..RuntimeState::default() }),
            limiter,
        });
        manager.schedule();
        Ok(manager)
    }

    pub fn current_settings(&self) -> Settings {
        self.settings.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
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

    fn emit_queues(&self, queues: &[Queue]) {
        let _ = self.app.emit("queues-changed", queues);
    }

    fn emit_categories(&self, categories: &[Category]) {
        let _ = self.app.emit("categories-changed", categories);
    }

    fn emit_toast(&self, message: impl Into<String>) {
        let _ = self.app.emit("app-toast", &serde_json::json!({ "message": message.into() }));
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
            let mut guard = self.settings.write().unwrap_or_else(|poisoned| poisoned.into_inner());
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
        let settings = self.current_settings();
        let queue_id = request.queue_id.as_deref().unwrap_or(DEFAULT_QUEUE_ID).trim().to_string();
        let queue = lock(&self.runtime)
            .queues
            .iter()
            .find(|queue| queue.id == queue_id)
            .cloned()
            .ok_or_else(|| "目标队列不存在，可能已被删除。".to_string())?;
        let directory_text = if request.directory.trim().is_empty() {
            queue.directory.clone().unwrap_or_else(|| settings.download_dir.clone())
        } else {
            request.directory.trim().to_string()
        };
        let directory = std::path::absolute(Path::new(&directory_text))
            .map_err(|error| format!("保存目录无效：{error}"))?;
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("无法创建保存目录“{}”：{error}", directory.display()))?;

        let auto_category = request.auto_category.unwrap_or(settings.auto_sort);
        let connections = request.connections.unwrap_or(settings.default_connections);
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
        let mut expected_sha = request.sha256.as_deref().map(str::trim).unwrap_or("").to_ascii_lowercase();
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
            let normalized = normalize_url(trimmed)
                .map_err(|error| format!("链接无法识别：{}\n{}", trimmed, error.message))?;
            urls.push(normalized);
        }
        if urls.is_empty() {
            return Err("请至少输入一个有效的 http:// 或 https:// 链接。".into());
        }

        let directory_string = directory.to_string_lossy().into_owned();
        let timestamp = now();
        let mut added = Vec::with_capacity(urls.len());
        let next_position = lock(&self.runtime)
            .records
            .iter()
            .filter(|record| record.queue_id == queue_id)
            .map(|record| record.position)
            .max()
            .map_or(0, |position| position.saturating_add(1));
        for (offset, url) in urls.into_iter().enumerate() {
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
                sha256: if expected_sha.is_empty() { None } else { Some(expected_sha.clone()) },
                error: None,
                created_at: timestamp.clone(),
                updated_at: timestamp.clone(),
                completed_at: None,
                resumed_from_bytes: 0,
                queue_id: queue_id.clone(),
                position: next_position.saturating_add(offset as i64),
                auto_category,
                category_id: None,
                pause_reason: None,
                attempts: 0,
                retry_at: None,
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
        let settings = self.current_settings();
        let local_now = Local::now();
        let weekday = local_now.weekday().number_from_monday() as u8;
        let minute = local_now.hour() as u16 * 60 + local_now.minute() as u16;
        let mut starts: Vec<TaskRecord> = Vec::new();
        {
            let mut runtime = lock(&self.runtime);
            let max = settings.max_concurrent as usize;
            if runtime.shutting_down || runtime.controls.len() >= max {
                return;
            }
            let free = max - runtime.controls.len();
            let mut active_by_queue: HashMap<String, u32> = HashMap::new();
            for id in runtime.controls.keys() {
                if let Some(record) = runtime.records.iter().find(|record| &record.id == id) {
                    *active_by_queue.entry(record.queue_id.clone()).or_default() += 1;
                }
            }
            let mut candidates = Vec::new();
            for record in &runtime.records {
                if record.status != TaskStatus::Queued
                    || runtime.controls.contains_key(&record.id)
                    || !retry_is_due(record.retry_at.as_deref())
                {
                    continue;
                }
                let Some(queue) = runtime.queues.iter().find(|queue| queue.id == record.queue_id) else {
                    continue;
                };
                if queue.paused || !scheduling::schedule_allows_at(queue, weekday, minute) {
                    continue;
                }
                if active_by_queue.get(&queue.id).copied().unwrap_or(0) >= queue.concurrency {
                    continue;
                }
                candidates.push((
                    queue.sort_order,
                    record.position,
                    record.created_at.clone(),
                    record.id.clone(),
                    queue.id.clone(),
                ));
            }
            // Higher-priority queues (smaller sort_order) run first; inside a
            // queue, explicit position decides and age breaks ties.
            candidates.sort();
            for (_, _, _, id, queue_id) in candidates {
                if starts.len() >= free {
                    break;
                }
                let Some(queue) = runtime.queues.iter().find(|queue| queue.id == queue_id) else {
                    continue;
                };
                if active_by_queue.get(&queue_id).copied().unwrap_or(0) >= queue.concurrency {
                    continue;
                }
                let token = CancellationToken::new();
                runtime.controls.insert(id.clone(), token);
                let Some(record) = runtime.records.iter_mut().find(|record| record.id == id) else {
                    runtime.controls.remove(&id);
                    continue;
                };
                record.status = TaskStatus::Downloading;
                record.speed_bps = 0;
                record.active_connections = 0;
                record.error = None;
                record.retry_at = None;
                record.pause_reason = None;
                record.updated_at = now();
                let snapshot = record.clone();
                self.persist_best_effort(&snapshot);
                starts.push(snapshot);
                *active_by_queue.entry(queue_id).or_default() += 1;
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

    /// Wake the scheduler periodically for retry deadlines and schedule windows.
    pub fn start_scheduler(self: &Arc<Self>) {
        let manager = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                if manager.is_shutting_down() {
                    break;
                }
                manager.schedule();
            }
        });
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
                    self.finish_task(&id, Outcome::Error(TaskError::new("credential_error", message)));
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

        if record.auto_category && record.file_name.is_none() {
            let category = {
                let ext = Path::new(&probe.filename)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(str::to_ascii_lowercase);
                lock(&self.runtime)
                    .categories
                    .iter()
                    .find(|category| ext.as_ref().is_some_and(|ext| category.extensions.contains(ext)))
                    .cloned()
            };
            if let Some(category) = category {
                if let Err(error) = std::fs::create_dir_all(&category.directory) {
                    self.finish_task(
                        &id,
                        Outcome::Error(TaskError::new(
                            "io_error",
                            format!("无法创建分类目录“{}”：{error}", category.directory),
                        )),
                    );
                    return;
                }
                let mut runtime = lock(&self.runtime);
                if let Some(record) = runtime.records.iter_mut().find(|task| task.id == id) {
                    record.category_id = Some(category.id);
                    record.directory = category.directory;
                }
            }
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
                let actual_name =
                    path.file_name().and_then(|name| name.to_str()).unwrap_or(&probe.filename).to_string();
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
            RunOptions { shared_limiter: Some(self.limiter.clone()) },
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
            || result.error.as_ref().is_some_and(|error| error.code == "interrupted")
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
                    let Some(record) = runtime.records.iter_mut().find(|task| task.id == id) else {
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
                        segment_progress: progress.segment_progress,
                    };
                    let snapshot = if due { Some(record.clone()) } else { None };
                    (update, snapshot)
                };
                if due {
                    lock(&self.runtime).last_progress_save.insert(id.to_string(), Instant::now());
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
                    let Some(record) = runtime.records.iter_mut().find(|task| task.id == id) else {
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
                    if record.status == TaskStatus::Pausing && new_status == TaskStatus::Downloading {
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
            DownloadEvent::Retry { attempt, delay_ms, message } => {
                eprintln!("mtd retry #{attempt} in {delay_ms} ms: {message}");
            }
        }
    }

    fn finish_task(self: &Arc<Self>, id: &str, outcome: Outcome) {
        let settings = self.current_settings();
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
                            || result.error.as_ref().is_some_and(|error| error.code == "interrupted");
                        if result.ok {
                            record.status = TaskStatus::Completed;
                            record.completed_at = Some(record.updated_at.clone());
                            record.error = None;
                            record.attempts = 0;
                            record.retry_at = None;
                            record.pause_reason = None;
                        } else if paused {
                            // A graceful shutdown interrupted this worker. Keep
                            // its checkpoint; on next launch this becomes Queued
                            // when auto-resume is enabled, Paused otherwise.
                            record.status =
                                if shutting_down { TaskStatus::Queued } else { TaskStatus::Paused };
                            record.error = None;
                            record.retry_at = None;
                        } else {
                            let error = result
                                .error
                                .map(error_from_info)
                                .unwrap_or_else(|| TaskError::new("download_failed", "下载失败，请重试。"));
                            apply_failure(record, error, &settings);
                        }
                    }
                    Outcome::Error(error) => {
                        apply_failure(record, error, &settings);
                    }
                    Outcome::Cancelled => {
                        record.status = if shutting_down { TaskStatus::Queued } else { TaskStatus::Paused };
                        record.error = None;
                        record.retry_at = None;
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
            if settings.notifications {
                let body = match &record.path {
                    Some(path) => format!("{} 已保存到 {}", record.name, path),
                    None => format!("{} 已下载完成", record.name),
                };
                if let Err(error) = self.app.notification().builder().title("下载完成").body(body).show()
                {
                    eprintln!("mtd: completion notification failed: {error}");
                }
            }
            let action = {
                let runtime = lock(&self.runtime);
                let statuses: Vec<TaskStatus> = runtime
                    .records
                    .iter()
                    .filter(|task| task.queue_id == record.queue_id)
                    .map(|task| task.status)
                    .collect();
                if scheduling::queue_all_completed(&statuses) {
                    runtime
                        .queues
                        .iter()
                        .find(|queue| queue.id == record.queue_id)
                        .map(|queue| queue.completion_action.clone())
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            };
            let action_result = match action.as_str() {
                "open_file" => platform::open_task(&record),
                "open_folder" => platform::reveal_task(&record),
                _ => Ok(()),
            };
            if let Err(error) = action_result {
                eprintln!("mtd: completion action failed: {error}");
            }
        }
        self.schedule();
    }

    pub fn pause_task(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.pause_task_with_reason(id, "user")
    }

    fn pause_task_with_reason(self: &Arc<Self>, id: &str, reason: &str) -> Result<(), String> {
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
                TaskStatus::Downloading | TaskStatus::Verifying | TaskStatus::Finalizing => {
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
            record.pause_reason = Some(reason.to_string());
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
                    record.retry_at = None;
                    record.pause_reason = None;
                    record.attempts = 0;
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
                    TaskStatus::Downloading | TaskStatus::Verifying | TaskStatus::Finalizing => {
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
                    record.pause_reason = Some("user".into());
                    record.retry_at = None;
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
                    record.retry_at = None;
                    record.pause_reason = None;
                    record.attempts = 0;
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

    // -- queues -------------------------------------------------------------

    pub fn list_queues(&self) -> Vec<Queue> {
        let mut queues = lock(&self.runtime).queues.clone();
        queues.sort_by_key(|queue| queue.sort_order);
        queues
    }

    pub fn save_queue(self: &Arc<Self>, mut incoming: Queue) -> Result<Queue, String> {
        if incoming.id.trim().is_empty() {
            incoming.id = Uuid::new_v4().to_string();
        }
        let existing = lock(&self.runtime).queues.iter().find(|queue| queue.id == incoming.id).cloned();
        if let Some(existing) = &existing {
            // Paused state is always changed through pause_queue / resume_queue
            // so an edit dialog can never strand active workers.
            incoming.paused = existing.paused;
            incoming.sort_order = existing.sort_order;
        } else {
            incoming.paused = false;
            incoming.sort_order = lock(&self.runtime)
                .queues
                .iter()
                .map(|queue| queue.sort_order)
                .max()
                .unwrap_or(-1)
                .saturating_add(1);
        }
        let queue = incoming.normalized()?;
        lock(&self.store).save_queue(&queue)?;
        {
            let mut runtime = lock(&self.runtime);
            if let Some(position) = runtime.queues.iter().position(|item| item.id == queue.id) {
                runtime.queues[position] = queue.clone();
            } else {
                runtime.queues.push(queue.clone());
            }
            runtime.queues.sort_by_key(|item| item.sort_order);
            self.emit_queues(&runtime.queues);
        }
        self.schedule();
        Ok(queue)
    }

    pub fn move_queue(self: &Arc<Self>, id: &str, direction: &str) -> Result<(), String> {
        let mut queues = self.list_queues();
        let Some(index) = queues.iter().position(|queue| queue.id == id) else {
            return Err("队列不存在，可能已被删除。".into());
        };
        let target = match direction {
            "up" if index > 0 => index - 1,
            "down" if index + 1 < queues.len() => index + 1,
            "up" | "down" => return Ok(()),
            _ => return Err("方向必须是 up 或 down。".into()),
        };
        queues.swap(index, target);
        for (order, queue) in queues.iter_mut().enumerate() {
            queue.sort_order = order as i64;
        }
        {
            let mut runtime = lock(&self.runtime);
            runtime.queues = queues.clone();
        }
        let store = lock(&self.store);
        for queue in &queues {
            store.save_queue(queue)?;
        }
        drop(store);
        self.emit_queues(&queues);
        self.schedule();
        Ok(())
    }

    pub fn delete_queue(self: &Arc<Self>, id: &str) -> Result<(), String> {
        if id == DEFAULT_QUEUE_ID {
            return Err("默认队列不能删除，但可以暂停或修改设置。".into());
        }
        let moved = {
            let mut runtime = lock(&self.runtime);
            let active = runtime.controls.keys().any(|task_id| {
                runtime.records.iter().any(|record| &record.id == task_id && record.queue_id == id)
            });
            if active {
                return Err("队列里还有正在下载的任务，请先暂停队列再删除。".into());
            }
            if !runtime.queues.iter().any(|queue| queue.id == id) {
                return Err("队列不存在，可能已被删除。".into());
            }
            let mut next_position = runtime
                .records
                .iter()
                .filter(|record| record.queue_id == DEFAULT_QUEUE_ID)
                .map(|record| record.position)
                .max()
                .map_or(0, |position| position.saturating_add(1));
            let mut moved = Vec::new();
            for record in &mut runtime.records {
                if record.queue_id != id {
                    continue;
                }
                record.queue_id = DEFAULT_QUEUE_ID.to_string();
                record.position = next_position;
                next_position = next_position.saturating_add(1);
                if record.pause_reason.as_deref() == Some("queue") {
                    record.pause_reason = None;
                    if record.status == TaskStatus::Paused || record.status == TaskStatus::Pausing {
                        record.status = TaskStatus::Queued;
                    }
                }
                record.updated_at = now();
                moved.push(record.clone());
            }
            runtime.queues.retain(|queue| queue.id != id);
            moved
        };
        let store = lock(&self.store);
        store.delete_queue(id)?;
        for record in &moved {
            store.save_task(record)?;
        }
        drop(store);
        for record in &moved {
            self.emit_update(record);
        }
        let queues = self.list_queues();
        self.emit_queues(&queues);
        self.schedule();
        Ok(())
    }

    pub fn pause_queue(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let queue_snapshot = {
            let mut runtime = lock(&self.runtime);
            let queue = runtime
                .queues
                .iter_mut()
                .find(|queue| queue.id == id)
                .ok_or_else(|| "队列不存在，可能已被删除。".to_string())?;
            if queue.paused {
                return Ok(());
            }
            queue.paused = true;
            queue.clone()
        };
        let snapshots = {
            let mut runtime = lock(&self.runtime);
            let controls = runtime.controls.clone();
            let mut changed = Vec::new();
            for record in &mut runtime.records {
                if record.queue_id != id {
                    continue;
                }
                match record.status {
                    TaskStatus::Queued => {
                        record.status = TaskStatus::Paused;
                        record.pause_reason = Some("queue".into());
                        record.speed_bps = 0;
                        record.active_connections = 0;
                        record.updated_at = now();
                        changed.push(record.clone());
                    }
                    TaskStatus::Downloading | TaskStatus::Verifying | TaskStatus::Finalizing => {
                        if let Some(token) = controls.get(&record.id) {
                            token.cancel();
                            record.status = TaskStatus::Pausing;
                        } else {
                            record.status = TaskStatus::Paused;
                        }
                        record.pause_reason = Some("queue".into());
                        record.speed_bps = 0;
                        record.active_connections = 0;
                        record.updated_at = now();
                        changed.push(record.clone());
                    }
                    _ => {}
                }
            }
            changed
        };
        lock(&self.store).save_queue(&queue_snapshot)?;
        self.emit_queues(&self.list_queues());
        for record in &snapshots {
            self.persist_best_effort(record);
            self.emit_update(record);
        }
        Ok(())
    }

    pub fn resume_queue(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let queue_snapshot = {
            let mut runtime = lock(&self.runtime);
            let queue = runtime
                .queues
                .iter_mut()
                .find(|queue| queue.id == id)
                .ok_or_else(|| "队列不存在，可能已被删除。".to_string())?;
            if !queue.paused {
                return Ok(());
            }
            queue.paused = false;
            queue.clone()
        };
        let snapshots = {
            let mut runtime = lock(&self.runtime);
            let mut changed = Vec::new();
            for record in &mut runtime.records {
                if record.queue_id == id
                    && record.status == TaskStatus::Paused
                    && record.pause_reason.as_deref() == Some("queue")
                {
                    record.status = TaskStatus::Queued;
                    record.pause_reason = None;
                    record.error = None;
                    record.updated_at = now();
                    changed.push(record.clone());
                }
            }
            changed
        };
        lock(&self.store).save_queue(&queue_snapshot)?;
        self.emit_queues(&self.list_queues());
        for record in &snapshots {
            self.persist_best_effort(record);
            self.emit_update(record);
        }
        self.schedule();
        Ok(())
    }

    pub fn move_task(self: &Arc<Self>, id: &str, direction: &str) -> Result<(), String> {
        let snapshots = {
            let mut runtime = lock(&self.runtime);
            let Some(record) = runtime.records.iter().find(|record| record.id == id) else {
                return Err("任务不存在或已被移除。".into());
            };
            let queue_id = record.queue_id.clone();
            let mut pending: Vec<usize> = runtime
                .records
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.queue_id == queue_id
                        && matches!(
                            item.status,
                            TaskStatus::Queued | TaskStatus::Paused | TaskStatus::Failed
                        )
                })
                .map(|(index, _)| index)
                .collect();
            pending.sort_by(|left, right| {
                runtime.records[*left].position.cmp(&runtime.records[*right].position).then_with(|| {
                    runtime.records[*left].created_at.cmp(&runtime.records[*right].created_at)
                })
            });
            let Some(current) = pending.iter().position(|index| runtime.records[*index].id == id) else {
                return Err("正在下载的任务不能调整顺序。".into());
            };
            let target = match direction {
                "up" if current > 0 => current - 1,
                "down" if current + 1 < pending.len() => current + 1,
                "up" | "down" => return Ok(()),
                _ => return Err("方向必须是 up 或 down。".into()),
            };
            let current_index = pending[current];
            let target_index = pending[target];
            let current_position = runtime.records[current_index].position;
            let target_position = runtime.records[target_index].position;
            runtime.records[current_index].position = target_position;
            runtime.records[target_index].position = current_position;
            if current_position == target_position {
                runtime.records[current_index].position = target as i64;
                runtime.records[target_index].position = current as i64;
            }
            vec![runtime.records[current_index].clone(), runtime.records[target_index].clone()]
        };
        for record in &snapshots {
            self.persist_best_effort(record);
            self.emit_update(record);
        }
        self.schedule();
        Ok(())
    }

    // -- categories ---------------------------------------------------------

    pub fn list_categories(&self) -> Vec<Category> {
        lock(&self.runtime).categories.clone()
    }

    pub fn save_category(self: &Arc<Self>, mut incoming: Category) -> Result<Category, String> {
        if incoming.id.trim().is_empty() {
            incoming.id = Uuid::new_v4().to_string();
        }
        let category = incoming.normalized()?;
        let mut categories = lock(&self.runtime).categories.clone();
        for other in categories.iter().filter(|item| item.id != category.id) {
            for extension in &category.extensions {
                if other.extensions.contains(extension) {
                    return Err(format!("扩展名 .{extension} 已由分类“{}”使用。", other.name));
                }
            }
        }
        let index = match categories.iter().position(|item| item.id == category.id) {
            Some(position) => {
                categories[position] = category.clone();
                position
            }
            None => {
                categories.push(category.clone());
                categories.len() - 1
            }
        };
        lock(&self.store).save_category(&category, index as i64)?;
        lock(&self.runtime).categories = categories.clone();
        self.emit_categories(&categories);
        Ok(category)
    }

    pub fn delete_category(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let changed_tasks = {
            let mut runtime = lock(&self.runtime);
            let before = runtime.categories.len();
            runtime.categories.retain(|category| category.id != id);
            if runtime.categories.len() == before {
                return Err("分类不存在，可能已被删除。".into());
            }
            let mut changed = Vec::new();
            for record in &mut runtime.records {
                if record.category_id.as_deref() == Some(id) {
                    record.category_id = None;
                    record.updated_at = now();
                    changed.push(record.clone());
                }
            }
            changed
        };
        lock(&self.store).delete_category(id)?;
        for record in &changed_tasks {
            self.persist_best_effort(record);
            self.emit_update(record);
        }
        let categories = self.list_categories();
        self.emit_categories(&categories);
        Ok(())
    }

    pub async fn remove_task(self: &Arc<Self>, id: &str, delete_partial: bool) -> Result<bool, String> {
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
            (record.status.clone(), record.expected_path())
        };
        let mut removed_partial = false;
        if delete_partial && target.0 != TaskStatus::Completed {
            if let Some(path) = &target.1 {
                let removed =
                    clean_output(path).map_err(|error| format!("无法清理未完成文件：{}", error.message))?;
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
            let (completed, remaining): (Vec<_>, Vec<_>) =
                runtime.records.drain(..).partition(|record| record.status == TaskStatus::Completed);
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
            std::fs::create_dir_all(path).map_err(|error| format!("无法创建或打开目录：{error}"))?;
        }
        platform::open_path(path)
    }

    pub async fn probe_url(&self, raw_url: &str) -> Result<ProbeView, String> {
        let url = normalize_url(raw_url.trim())
            .map_err(|error| format!("{}\n{}", error.message, error.hint.unwrap_or_default()))?;
        let directory = PathBuf::from(self.current_settings().download_dir);
        let spec = DownloadSpec::new(url, directory);
        let result = probe(&spec).await.map_err(|error| match error.hint {
            Some(hint) if !hint.is_empty() => format!("{}\n{}", error.message, hint),
            _ => error.message,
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
