use mtd_core::{DownloadResult, ErrorInfo, PlanInfo};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct FileJson {
    pub ok: bool,
    pub status: String,
    pub url: Option<String>,
    pub final_url: Option<String>,
    pub path: Option<String>,
    pub total_bytes: Option<u64>,
    pub bytes: u64,
    pub sha256: Option<String>,
    pub connections: u32,
    pub range_supported: Option<bool>,
    pub resumed_from_bytes: u64,
    pub restarted: bool,
    pub duration_seconds: f64,
    pub error: Option<ErrorInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl FileJson {
    pub fn from_result(mut result: DownloadResult, configured_connections: u32) -> Self {
        if result.status == "paused" {
            result.status = "interrupted".into();
        }
        if result.connections == 0 {
            result.connections = configured_connections;
        }
        if result.status == "interrupted" && result.error.is_none() {
            result.error = Some(ErrorInfo {
                code: "interrupted".into(),
                message: "download interrupted; partial data is kept for resume".into(),
                hint: None,
            });
        }
        if !result.ok && result.error.is_none() {
            result.error = Some(ErrorInfo {
                code: "unexpected".into(),
                message: "download ended without a result".into(),
                hint: None,
            });
        }
        Self {
            ok: result.ok,
            status: result.status,
            url: result.url,
            final_url: result.final_url,
            path: result.path,
            total_bytes: result.total_bytes,
            bytes: result.bytes,
            sha256: result.sha256,
            connections: result.connections,
            range_supported: result.range_supported,
            resumed_from_bytes: result.resumed_from_bytes,
            restarted: result.restarted,
            duration_seconds: (result.duration_seconds * 100.0).round() / 100.0,
            error: result.error,
            plan: result.plan,
            removed: result.removed,
            warnings: result.warnings,
        }
    }

    pub fn usage_error(url: Option<String>, error: ErrorInfo) -> Self {
        Self {
            ok: false,
            status: "error".into(),
            url,
            final_url: None,
            path: None,
            total_bytes: None,
            bytes: 0,
            sha256: None,
            connections: 0,
            range_supported: None,
            resumed_from_bytes: 0,
            restarted: false,
            duration_seconds: 0.0,
            error: Some(error),
            plan: None,
            removed: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct BatchJson {
    pub ok: bool,
    pub status: &'static str,
    pub urls: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub skipped: usize,
    pub duration_seconds: f64,
    pub files: Vec<FileJson>,
}

pub fn exit_code_for(result: &DownloadResult) -> i32 {
    if result.ok {
        return 0;
    }
    if result.status == "paused" || result.status == "interrupted" {
        return 130;
    }
    match result.error.as_ref().map(|error| error.code.as_str()) {
        Some("bad_url" | "usage") => 2,
        Some("target_exists") => 5,
        Some("locked") => 6,
        Some("verification_failed" | "size_mismatch") => 4,
        Some("interrupted") => 130,
        _ => 3,
    }
}

pub fn exit_code_for_json(file: &FileJson) -> i32 {
    if file.ok {
        return 0;
    }
    if file.status == "interrupted" {
        return 130;
    }
    match file.error.as_ref().map(|error| error.code.as_str()) {
        Some("bad_url" | "usage") => 2,
        Some("target_exists") => 5,
        Some("locked") => 6,
        Some("verification_failed" | "size_mismatch") => 4,
        Some("interrupted") => 130,
        _ => 3,
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn format_rate(bytes_per_second: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_second))
}
