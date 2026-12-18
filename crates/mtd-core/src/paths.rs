use percent_encoding::percent_decode_str;
use std::path::{Path, PathBuf};
use url::Url;

pub(crate) fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

pub(crate) fn part_paths(final_path: &Path) -> (PathBuf, PathBuf) {
    let part = append_suffix(final_path, ".part");
    let state = append_suffix(final_path, ".part.json");
    (part, state)
}

/// Make a cross-platform file name that is safe on Windows, where the desktop
/// app primarily runs. Invalid characters become `_`, reserved DOS device names
/// are prefixed, and the result is bounded while preserving a short extension.
pub fn sanitize_filename(raw: &str) -> String {
    let mut value = String::with_capacity(raw.len());
    for character in raw.chars() {
        if character == '/' || character == '\\' || character.is_control() {
            value.push('_');
        } else if matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            value.push('_');
        } else {
            value.push(character);
        }
    }
    let mut value = value.trim().trim_end_matches(['.', ' ']).to_string();
    if value.is_empty() || value == "." || value == ".." {
        value = "download".to_string();
    }

    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = value.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if reserved.contains(&stem.as_str()) {
        value.insert(0, '_');
    }
    truncate_name(&value, 150)
}

fn truncate_name(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let extension = Path::new(value)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| ext.chars().count() <= 16)
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    let keep = max_chars.saturating_sub(extension.chars().count());
    let mut stem: String = value.chars().take(keep).collect();
    while stem.ends_with([' ', '.']) {
        stem.pop();
    }
    if stem.is_empty() {
        stem.push_str("download");
    }
    format!("{stem}{extension}")
}

fn disposition_parts(value: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            parts.last_mut().unwrap().push(character);
            escaped = false;
            continue;
        }
        if character == '\\' && quoted {
            escaped = true;
        } else if character == '"' {
            quoted = !quoted;
            parts.last_mut().unwrap().push(character);
        } else if character == ';' && !quoted {
            parts.push(String::new());
        } else {
            parts.last_mut().unwrap().push(character);
        }
    }
    parts
}

fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].replace("\\\"", "\"")
    } else {
        trimmed.to_string()
    }
}

/// Extract the RFC 6266 `filename*` (preferred) or `filename` parameter.
pub fn filename_from_content_disposition(value: &str) -> Option<String> {
    let mut plain: Option<String> = None;
    let mut extended: Option<String> = None;
    for part in disposition_parts(value).into_iter().skip(1) {
        let Some((key, raw_value)) = part.split_once('=') else { continue };
        let key = key.trim().to_ascii_lowercase();
        if key == "filename*" {
            let raw = unquote(raw_value);
            let encoded = raw.splitn(3, '\'').nth(2).unwrap_or(raw.as_str());
            extended = Some(percent_decode_str(encoded).decode_utf8_lossy().into_owned());
        } else if key == "filename" {
            plain = Some(unquote(raw_value));
        }
    }
    extended.or(plain).filter(|name| !name.trim().is_empty())
}

pub(crate) fn filename_from_url(url: &Url) -> Option<String> {
    let segment = url.path_segments()?.filter(|part| !part.is_empty()).last()?;
    let decoded = percent_decode_str(segment).decode_utf8_lossy().into_owned();
    Some(decoded).filter(|name| !name.trim().is_empty())
}

pub(crate) fn choose_filename(
    requested: Option<&str>,
    content_disposition: Option<&str>,
    final_url: &Url,
) -> String {
    if let Some(name) = requested.filter(|name| !name.trim().is_empty()) {
        return sanitize_filename(name);
    }
    if let Some(name) = content_disposition.and_then(filename_from_content_disposition) {
        return sanitize_filename(&name);
    }
    filename_from_url(final_url)
        .map(|name| sanitize_filename(&name))
        .unwrap_or_else(|| "download".to_string())
}

/// Find a non-existing sibling by appending " (1)", " (2)", ... before the extension.
pub fn available_path(path: &Path) -> PathBuf {
    if !path.exists() && !append_suffix(path, ".part").exists() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("download");
    let extension = path.extension().and_then(|ext| ext.to_str());
    for number in 1..=100_000u32 {
        let candidate_name = match extension {
            Some(ext) if !ext.is_empty() => format!("{stem} ({number}).{ext}"),
            _ => format!("{stem} ({number})"),
        };
        let candidate = parent.join(candidate_name);
        if !candidate.exists() && !append_suffix(&candidate, ".part").exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem} (copy){}", extension.map(|ext| format!(".{ext}")).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_windows_names() {
        assert_eq!(sanitize_filename("a/b:c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("  ...  "), "download");
        assert_eq!(sanitize_filename("..\\..\\evil.txt"), ".._.._evil.txt");
        let long = format!("{}.zip", "x".repeat(200));
        assert!(sanitize_filename(&long).chars().count() <= 150);
        assert!(sanitize_filename(&long).ends_with(".zip"));
    }

    #[test]
    fn content_disposition_forms() {
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"report 1.pdf\"").unwrap(),
            "report 1.pdf"
        );
        assert_eq!(
            filename_from_content_disposition(
                "attachment; filename=fallback.txt; filename*=UTF-8''%E6%B5%8B%E8%AF%95.txt"
            )
            .unwrap(),
            "测试.txt"
        );
        assert_eq!(filename_from_content_disposition("inline; filename=a;b.txt").unwrap(), "a");
    }

    #[test]
    fn name_from_url_and_collisions() {
        let url = Url::parse("https://example.com/a/My%20File.bin?x=1").unwrap();
        assert_eq!(choose_filename(None, None, &url), "My File.bin");
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("file.bin");
        std::fs::write(&first, b"x").unwrap();
        assert_eq!(available_path(&first), directory.path().join("file (1).bin"));
    }
}
