use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MtdError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

impl MtdError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), hint: None }
    }

    pub fn hinted(
        code: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self { code: code.into(), message: message.into(), hint: Some(hint.into()) }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new("usage", message)
    }

    pub fn io(context: impl fmt::Display, error: impl fmt::Display) -> Self {
        Self::new("io_error", format!("{context}: {error}"))
    }

    pub fn info(&self) -> ErrorInfo {
        ErrorInfo {
            code: self.code.clone(),
            message: self.message.clone(),
            hint: self.hint.clone(),
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self.code.as_str() {
            "usage" | "bad_url" => 2,
            "verification_failed" | "size_mismatch" => 4,
            "target_exists" => 5,
            "locked" => 6,
            "interrupted" => 130,
            _ => 3,
        }
    }

    pub fn is_retryable_code(code: &str) -> bool {
        matches!(code, "http_error" | "timeout" | "network_error")
    }
}

impl fmt::Display for MtdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for MtdError {}

impl From<std::io::Error> for MtdError {
    fn from(value: std::io::Error) -> Self {
        Self::new("io_error", value.to_string())
    }
}

pub(crate) fn reqwest_error(context: &str, error: reqwest::Error) -> MtdError {
    let code = if error.is_timeout() {
        "timeout"
    } else if error.is_builder() {
        "usage"
    } else {
        "network_error"
    };
    let detail = format!("{context}: {error}");
    let lower = detail.to_lowercase();
    let code = if lower.contains("certificate") || lower.contains("tls") {
        "tls_error"
    } else {
        code
    };
    MtdError::new(code, detail)
}
