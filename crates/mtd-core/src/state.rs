use crate::error::MtdError;
use crate::{now_iso, CONTRACT_SCHEMA};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SegmentState {
    pub start: u64,
    pub end: u64,
    pub done: u64,
}

impl SegmentState {
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
    pub fn remaining(&self) -> u64 {
        self.len().saturating_sub(self.done)
    }
    pub fn position(&self) -> u64 {
        self.start + self.done
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateFile {
    #[serde(default = "default_version")]
    pub version: u32,
    pub mode: String,
    pub url: String,
    #[serde(default)]
    pub final_url: Option<String>,
    pub path: PathBuf,
    #[serde(default)]
    pub total_size: Option<u64>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub supports_range: bool,
    #[serde(default = "default_connections")]
    pub connections: u32,
    #[serde(default)]
    pub segments: Vec<SegmentState>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub verification_failed: bool,
}

fn default_version() -> u32 {
    1
}
fn default_connections() -> u32 {
    8
}

impl StateFile {
    pub fn new_multi(
        url: &str,
        final_url: &str,
        path: &Path,
        total: u64,
        segments: Vec<SegmentState>,
        etag: Option<String>,
        last_modified: Option<String>,
        connections: u32,
    ) -> Self {
        let now = now_iso();
        Self {
            version: CONTRACT_SCHEMA,
            mode: "multi".into(),
            url: url.into(),
            final_url: Some(final_url.into()),
            path: path.to_path_buf(),
            total_size: Some(total),
            etag,
            last_modified,
            supports_range: true,
            connections,
            segments,
            bytes: 0,
            created_at: now.clone(),
            updated_at: now,
            verification_failed: false,
        }
    }

    pub fn new_single(
        url: &str,
        final_url: &str,
        path: &Path,
        total: Option<u64>,
        etag: Option<String>,
        last_modified: Option<String>,
    ) -> Self {
        let now = now_iso();
        Self {
            version: CONTRACT_SCHEMA,
            mode: "single".into(),
            url: url.into(),
            final_url: Some(final_url.into()),
            path: path.to_path_buf(),
            total_size: total,
            etag,
            last_modified,
            supports_range: false,
            connections: 0,
            segments: Vec::new(),
            bytes: 0,
            created_at: now.clone(),
            updated_at: now,
            verification_failed: false,
        }
    }

    pub fn done_bytes(&self) -> u64 {
        if self.mode == "multi" {
            self.segments
                .iter()
                .map(|segment| segment.done.min(segment.len()))
                .sum()
        } else {
            self.bytes
        }
    }

    pub fn validate(&self) -> bool {
        if self.version == 0 || self.version > CONTRACT_SCHEMA {
            return false;
        }
        match self.mode.as_str() {
            "multi" => {
                let Some(total) = self.total_size else { return false };
                if total == 0 || !self.supports_range {
                    return false;
                }
                let mut position = 0u64;
                for segment in &self.segments {
                    if segment.start != position || segment.end <= segment.start {
                        return false;
                    }
                    if segment.done > segment.end - segment.start {
                        return false;
                    }
                    position = segment.end;
                }
                position == total
            }
            "single" => {
                if let Some(total) = self.total_size {
                    if self.bytes > total {
                        return false;
                    }
                }
                true
            }
            _ => false,
        }
    }
}

pub fn read_state_file(path: &Path) -> Result<StateFile, MtdError> {
    let text = fs::read_to_string(path).map_err(|error| MtdError::io("read state file", error))?;
    let state: StateFile = serde_json::from_str(&text)
        .map_err(|error| MtdError::new("state_corrupt", format!("invalid state file: {error}")))?;
    Ok(state)
}

/// Write JSON through a sibling temp file, fsync it, then replace the target.
/// The coordinator is the only writer; a crash can therefore leave either the
/// old complete state or the new complete state, never a half-written one.
pub fn atomic_write_state(path: &Path, state: &StateFile) -> Result<(), MtdError> {
    let tmp = crate::paths::append_suffix(path, ".tmp");
    let payload = serde_json::to_vec_pretty(state)
        .map_err(|error| MtdError::new("state_write", format!("serialize state: {error}")))?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp)
        .map_err(|error| MtdError::io("create state temp file", error))?;
    file.write_all(&payload).map_err(|error| MtdError::io("write state temp file", error))?;
    file.write_all(b"\n").map_err(|error| MtdError::io("write state temp file", error))?;
    file.sync_all().map_err(|error| MtdError::io("flush state temp file", error))?;
    drop(file);
    fs::rename(&tmp, path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        MtdError::io("publish state file", error)
    })?;
    Ok(())
}

pub fn remove_if_exists(path: &Path) -> Result<(), MtdError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(MtdError::io(format!("remove {}", path.display()), error)),
    }
}

/// Flush file data to disk, then atomically save the state snapshot.
pub fn persist_checkpoint(
    part_path: &Path,
    state_path: &Path,
    state: &StateFile,
) -> Result<(), MtdError> {
    // Windows requires write access for FlushFileBuffers; a read-only handle
    // fails with ERROR_ACCESS_DENIED even though the data is already on disk.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(part_path)
        .map_err(|error| MtdError::io("open part file for flush", error))?;
    file.sync_data().map_err(|error| MtdError::io("flush part file", error))?;
    drop(file);
    atomic_write_state(state_path, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segments(total: u64) -> Vec<SegmentState> {
        vec![
            SegmentState { start: 0, end: total / 2, done: 1 },
            SegmentState { start: total / 2, end: total, done: 0 },
        ]
    }

    #[test]
    fn validates_contiguous_partitions() {
        let mut state = StateFile::new_multi(
            "https://e/x",
            "https://e/x",
            Path::new("x"),
            100,
            vec![
                SegmentState { start: 0, end: 50, done: 5 },
                SegmentState { start: 50, end: 100, done: 0 },
            ],
            None,
            None,
            2,
        );
        assert!(state.validate());
        state.segments[1].start = 49;
        assert!(!state.validate());
        state.segments[1].start = 50;
        state.segments[0].done = 51;
        assert!(!state.validate());
        assert_eq!(state.done_bytes(), 50, "progress never exceeds the segment");
        state.segments[0].done = 5;
        assert!(state.validate());
        assert_eq!(state.done_bytes(), 5);
    }

    #[test]
    fn v1_state_loads_with_v2_defaults_and_checkpoints_atomically() {
        let directory = tempfile::tempdir().unwrap();
        let state_path = directory.path().join("x.part.json");
        let legacy = r#"{"version":1,"mode":"multi","url":"https://e/x","final_url":"https://e/x","path":"out.bin","total_size":4,"etag":"\"a\"","last_modified":null,"supports_range":true,"connections":1,"segments":[{"start":0,"end":4,"done":2}],"created_at":"2025-01-01T00:00:00Z","updated_at":"2025-01-01T00:00:00Z"}"#;
        fs::write(&state_path, legacy).unwrap();
        let state = read_state_file(&state_path).unwrap();
        assert_eq!(state.version, 1);
        assert!(state.validate());
        assert_eq!(state.done_bytes(), 2);
        let part = directory.path().join("x.part");
        fs::write(&part, vec![0u8; 4]).unwrap();
        let mut upgraded = state.clone();
        upgraded.version = 2;
        persist_checkpoint(&part, &state_path, &upgraded).unwrap();
        assert_eq!(read_state_file(&state_path).unwrap().version, 2);
        assert!(!directory.path().join("x.part.json.tmp").exists());
    }
}
