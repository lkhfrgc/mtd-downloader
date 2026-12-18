use keyring::{Entry, Error as KeyringError};

pub const SERVICE: &str = "local.mtd.downloader";

fn entry(task_id: &str) -> Result<Entry, String> {
    Entry::new(SERVICE, task_id).map_err(|error| format!("无法访问系统凭据库：{error}"))
}

pub fn save_headers(task_id: &str, headers: &[(String, String)]) -> Result<(), String> {
    if headers.is_empty() {
        return Ok(());
    }
    let payload = serde_json::to_string(headers)
        .map_err(|error| format!("无法序列化请求头：{error}"))?;
    entry(task_id)?
        .set_password(&payload)
        .map_err(|error| format!("无法把请求头保存到系统凭据库：{error}"))
}

pub fn load_headers(task_id: &str) -> Result<Option<Vec<(String, String)>>, String> {
    match entry(task_id)?.get_password() {
        Ok(payload) => serde_json::from_str(&payload)
            .map(Some)
            .map_err(|error| format!("系统凭据库中的请求头格式无效：{error}")),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(error) => Err(format!("无法从系统凭据库读取请求头：{error}")),
    }
}

pub fn delete_headers(task_id: &str) {
    if let Ok(entry) = entry(task_id) {
        if let Err(error) = entry.delete_credential() {
            if !matches!(error, KeyringError::NoEntry) {
                eprintln!("mtd: could not remove credential for {task_id}: {error}");
            }
        }
    }
}

/// Parses the textarea format used by both v1 and v2: one `Name: value` per line.
pub fn parse_header_text(text: &str) -> Result<Vec<(String, String)>, String> {
    if text.len() > 32 * 1024 {
        return Err("请求头内容过长（最多 32 KB）。".into());
    }
    let mut headers = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(format!("请求头第 {} 行缺少冒号，应为“名称: 值”。", index + 1));
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty()
            || !name.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || b"!#$%&'*+-.^_`|~".contains(&byte)
            })
        {
            return Err(format!("请求头第 {} 行的名称不是合法的 HTTP 头名称。", index + 1));
        }
        if value.bytes().any(|byte| byte == b'\r' || byte == b'\n' || byte == 0) {
            return Err(format!("请求头第 {} 行包含非法控制字符。", index + 1));
        }
        headers.push((name.to_string(), value.to_string()));
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::parse_header_text;

    #[test]
    fn parses_and_rejects_headers() {
        let parsed = parse_header_text("Cookie: a=b\n\nX-Test: 1\n# comment").unwrap();
        assert_eq!(
            parsed,
            vec![
                ("Cookie".to_string(), "a=b".to_string()),
                ("X-Test".to_string(), "1".to_string())
            ]
        );
        assert!(parse_header_text("Broken line").is_err());
        assert!(parse_header_text("Bad Name: value").is_err());
    }
}
