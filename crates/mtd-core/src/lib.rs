//! Shared download engine for the `mtd` CLI and desktop task manager.
//!
//! The crate intentionally knows nothing about a UI framework. A caller creates a
//! [`DownloadSpec`], subscribes to a [`DownloadHandle`], and receives a
//! [`DownloadResult`] when the session ends. Bytes are committed in bounded blocks;
//! a state file is only advanced after data has been flushed, and the final name is
//! only published after size and (optional) SHA-256 verification.

mod api;
mod error;
mod http;
mod lock;
mod paths;
mod rate;
mod state;
mod transfer;
mod validate;

pub use api::{
    apply_conflict_policy, clean_output, derive_filename_for_url, probe, spawn_download, DownloadControl,
    DownloadEvent, DownloadHandle, DownloadResult, PlanInfo, ProbeResult, ProgressUpdate, RunOptions,
    SegmentProgress,
};
pub use error::{ErrorInfo, MtdError};
pub use lock::data_root;
pub use rate::RateLimiter;
pub use validate::{normalize_url, parse_rate, parse_size, validate_sha256};

use serde::{Deserialize, Serialize};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CONTRACT_SCHEMA: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadSpec {
    pub url: String,
    pub directory: std::path::PathBuf,
    /// `Some` means "use this file name (sanitized)"; `None` derives a safe name
    /// from Content-Disposition, then the final URL, then `download`.
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default = "default_connections")]
    pub connections: u32,
    #[serde(default)]
    pub adaptive: bool,
    #[serde(default = "default_min_chunk_size")]
    pub min_chunk_size: u64,
    #[serde(default)]
    pub no_range: bool,
    #[serde(default = "default_timeout")]
    pub timeout_secs: f64,
    #[serde(default = "default_retries")]
    pub retries: u32,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub limit_rate: u64,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub no_hash: bool,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub conflict: ConflictPolicy,
    #[serde(default)]
    pub insecure: bool,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub no_lock: bool,
    #[serde(default)]
    pub dry_run: bool,
}

impl DownloadSpec {
    pub fn new(url: impl Into<String>, directory: impl Into<std::path::PathBuf>) -> Self {
        Self {
            url: url.into(),
            directory: directory.into(),
            file_name: None,
            connections: default_connections(),
            adaptive: false,
            min_chunk_size: default_min_chunk_size(),
            no_range: false,
            timeout_secs: default_timeout(),
            retries: default_retries(),
            headers: Vec::new(),
            user_agent: None,
            referer: None,
            limit_rate: 0,
            expected_sha256: None,
            no_hash: false,
            overwrite: false,
            conflict: ConflictPolicy::Error,
            insecure: false,
            proxy: None,
            no_lock: false,
            dry_run: false,
        }
    }
}

fn default_connections() -> u32 {
    8
}
fn default_min_chunk_size() -> u64 {
    1024 * 1024
}
fn default_timeout() -> f64 {
    30.0
}
fn default_retries() -> u32 {
    5
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ConflictPolicy {
    #[default]
    Error,
    Overwrite,
    Rename,
    Skip,
}

pub(crate) fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn user_agent_default() -> &'static str {
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
}
