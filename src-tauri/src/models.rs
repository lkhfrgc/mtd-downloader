use mtd_core::ConflictPolicy;
use serde::{Deserialize, Serialize};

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
        matches!(
            self,
            Self::Downloading | Self::Pausing | Self::Verifying | Self::Finalizing
        )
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
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
        }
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
}

impl TaskRecord {
    pub fn expected_path(&self) -> Option<std::path::PathBuf> {
        if let Some(path) = &self.path {
            return Some(std::path::PathBuf::from(path));
        }
        self.file_name
            .as_ref()
            .map(|name| std::path::PathBuf::from(&self.directory).join(name))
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
