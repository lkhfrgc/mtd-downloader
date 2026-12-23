use mtd_core::ConflictPolicy;
use serde::{Deserialize, Serialize};

pub const DEFAULT_QUEUE_ID: &str = "default";

pub fn default_queue_id() -> String {
    DEFAULT_QUEUE_ID.to_string()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Downloading,
    Pausing,
    Paused,
    Verifying,
    Finalizing,
    Completed,
    Failed,
}

impl TaskStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Downloading | Self::Pausing | Self::Verifying | Self::Finalizing)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl TaskError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), hint: None }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        if !hint.trim().is_empty() {
            self.hint = Some(hint);
        }
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub id: String,
    pub url: String,
    pub name: String,
    pub directory: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    pub status: TaskStatus,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub speed_bps: u64,
    pub connections: u32,
    #[serde(default)]
    pub active_connections: u32,
    pub adaptive: bool,
    #[serde(default)]
    pub limit_rate: u64,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub conflict: ConflictPolicy,
    #[serde(default)]
    pub has_headers: bool,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub error: Option<TaskError>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub resumed_from_bytes: u64,
    #[serde(default = "default_queue_id")]
    pub queue_id: String,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub auto_category: bool,
    #[serde(default)]
    pub category_id: Option<String>,
    #[serde(default)]
    pub pause_reason: Option<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub retry_at: Option<String>,
}

impl TaskRecord {
    pub fn expected_path(&self) -> Option<std::path::PathBuf> {
        if let Some(path) = &self.path {
            return Some(std::path::PathBuf::from(path));
        }
        self.file_name.as_ref().map(|name| std::path::PathBuf::from(&self.directory).join(name))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub download_dir: String,
    pub default_connections: u32,
    pub adaptive: bool,
    pub max_concurrent: u32,
    pub global_rate_limit: u64,
    pub close_to_tray: bool,
    pub notifications: bool,
    pub default_conflict: ConflictPolicy,
    pub auto_resume: bool,
    /// New installs turn this on explicitly; old settings deserialize `false`
    /// so an upgrade never silently moves files to different folders.
    pub auto_sort: bool,
    pub clipboard_watch: bool,
    pub browser_capture: bool,
    pub retry_enabled: bool,
    pub retry_max_attempts: u32,
    pub retry_base_delay_secs: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: dirs::download_dir()
                .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .to_string_lossy()
                .into_owned(),
            default_connections: 8,
            adaptive: true,
            max_concurrent: 2,
            global_rate_limit: 0,
            close_to_tray: true,
            notifications: true,
            default_conflict: ConflictPolicy::Rename,
            auto_resume: true,
            auto_sort: false,
            clipboard_watch: false,
            browser_capture: true,
            retry_enabled: true,
            retry_max_attempts: 3,
            retry_base_delay_secs: 5,
        }
    }
}

impl Settings {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.download_dir = self.download_dir.trim().to_string();
        if self.download_dir.is_empty() {
            return Err("默认保存目录不能为空。".into());
        }
        if !(1..=32).contains(&self.default_connections) {
            return Err("默认连接数必须在 1 到 32 之间。".into());
        }
        if !(1..=16).contains(&self.max_concurrent) {
            return Err("同时下载的任务数必须在 1 到 16 之间。".into());
        }
        if self.global_rate_limit > 1000 * 1024 * 1024 * 1024 {
            return Err("总限速数值过大，请使用更小的值。".into());
        }
        if self.retry_max_attempts > 10 {
            return Err("自动重试次数不能超过 10 次。".into());
        }
        if !(1..=300).contains(&self.retry_base_delay_secs) {
            return Err("自动重试基础间隔必须在 1 到 300 秒之间。".into());
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTasksRequest {
    pub urls: Vec<String>,
    pub directory: String,
    #[serde(default)]
    pub connections: Option<u32>,
    #[serde(default)]
    pub adaptive: Option<bool>,
    #[serde(default)]
    pub limit_rate: Option<u64>,
    #[serde(default)]
    pub overwrite: Option<bool>,
    #[serde(default)]
    pub conflict: Option<ConflictPolicy>,
    #[serde(default)]
    pub headers: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub queue_id: Option<String>,
    #[serde(default)]
    pub auto_category: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Queue {
    pub id: String,
    pub name: String,
    pub sort_order: i64,
    /// Per-queue cap. The global `Settings::max_concurrent` still applies.
    pub concurrency: u32,
    pub paused: bool,
    pub schedule_enabled: bool,
    /// Local-time window in minutes from midnight. `end` may be 1440.
    pub schedule_start_minute: u16,
    pub schedule_end_minute: u16,
    /// ISO weekdays (1 = Monday … 7 = Sunday) on which a window may start.
    pub schedule_days: Vec<u8>,
    /// `none`, `open_file` or `open_folder`.
    pub completion_action: String,
    #[serde(default)]
    pub directory: Option<String>,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            id: default_queue_id(),
            name: "默认队列".into(),
            sort_order: 0,
            concurrency: 2,
            paused: false,
            schedule_enabled: false,
            schedule_start_minute: 0,
            schedule_end_minute: 1440,
            schedule_days: (1..=7).collect(),
            completion_action: "none".into(),
            directory: None,
        }
    }
}

impl Queue {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = self.id.trim().to_string();
        if self.id.is_empty() {
            return Err("队列 id 不能为空。".into());
        }
        self.name = self.name.trim().to_string();
        if self.name.is_empty() || self.name.chars().count() > 40 {
            return Err("队列名称应为 1 到 40 个字符。".into());
        }
        if !(1..=16).contains(&self.concurrency) {
            return Err("每个队列的同时下载任务数必须在 1 到 16 之间。".into());
        }
        if !matches!(self.completion_action.as_str(), "none" | "open_file" | "open_folder") {
            return Err("未知的完成后动作。".into());
        }
        if self.schedule_enabled {
            if self.schedule_start_minute >= 1440
                || !(1..=1440).contains(&self.schedule_end_minute)
                || self.schedule_start_minute == self.schedule_end_minute
            {
                return Err("时间窗的开始和结束时间无效。".into());
            }
            self.schedule_days.sort_unstable();
            self.schedule_days.dedup();
            if self.schedule_days.is_empty() || self.schedule_days.iter().any(|day| !(1..=7).contains(day))
            {
                return Err("时间窗至少要选择一天。".into());
            }
        }
        self.directory =
            self.directory.take().map(|path| path.trim().to_string()).filter(|path| !path.is_empty());
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Category {
    pub id: String,
    pub name: String,
    pub directory: String,
    /// Lower-case extensions without a leading dot.
    pub extensions: Vec<String>,
}

impl Default for Category {
    fn default() -> Self {
        Self {
            id: String::new(), name: "新分类".into(), directory: String::new(), extensions: Vec::new()
        }
    }
}

impl Category {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = self.id.trim().to_string();
        if self.id.is_empty() {
            return Err("分类 id 不能为空。".into());
        }
        self.name = self.name.trim().to_string();
        if self.name.is_empty() || self.name.chars().count() > 30 {
            return Err("分类名称应为 1 到 30 个字符。".into());
        }
        self.directory = self.directory.trim().to_string();
        if self.directory.is_empty() {
            return Err("分类保存目录不能为空。".into());
        }
        let mut extensions = Vec::new();
        for raw in &self.extensions {
            let ext = raw.trim().trim_start_matches('.').to_ascii_lowercase();
            if !ext.is_empty() && !extensions.contains(&ext) {
                if ext.len() > 16 || !ext.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                    return Err(format!("扩展名“{raw}”无效。"));
                }
                extensions.push(ext);
            }
        }
        if extensions.is_empty() {
            return Err("每个分类至少需要一个扩展名。".into());
        }
        self.extensions = extensions;
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgress {
    pub id: String,
    pub bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub active_connections: u32,
    pub connections: u32,
    /// Live byte ranges from the engine. Empty when the current transfer has
    /// no range breakdown (single-stream fallback or unknown length).
    pub segment_progress: Vec<mtd_core::SegmentProgress>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeView {
    pub url: String,
    pub final_url: String,
    pub filename: String,
    pub total_size: Option<u64>,
    pub supports_range: bool,
    pub warnings: Vec<String>,
}
