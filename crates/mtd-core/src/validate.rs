use crate::error::MtdError;
use url::Url;

pub fn normalize_url(raw: &str) -> Result<Url, MtdError> {
    let trimmed = raw.trim();
    let mut url = Url::parse(trimmed).map_err(|error| {
        MtdError::hinted(
            "bad_url",
            format!("invalid URL {raw:?}: {error}"),
            "URLs must be absolute http:// or https:// addresses",
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(MtdError::hinted(
            "bad_url",
            format!("unsupported URL scheme {:?}", url.scheme()),
            "only http and https are supported",
        ));
    }
    if url.host_str().is_none() {
        return Err(MtdError::new("bad_url", "URL has no host"));
    }
    url.set_fragment(None);
    Ok(url)
}

pub fn parse_size(text: &str) -> Result<u64, MtdError> {
    let value = text.trim().replace('_', "");
    if value.is_empty() {
        return Err(MtdError::usage("size must not be empty"));
    }
    let lower = value.to_ascii_lowercase();
    let (number, multiplier) = if let Some(number) = lower.strip_suffix("gib") {
        (number, 1024u64.pow(3))
    } else if let Some(number) = lower.strip_suffix("mib") {
        (number, 1024u64.pow(2))
    } else if let Some(number) = lower.strip_suffix("kib") {
        (number, 1024)
    } else if let Some(number) = lower.strip_suffix('g') {
        (number, 1024u64.pow(3))
    } else if let Some(number) = lower.strip_suffix('m') {
        (number, 1024u64.pow(2))
    } else if let Some(number) = lower.strip_suffix('k') {
        (number, 1024)
    } else if let Some(number) = lower.strip_suffix('b') {
        (number, 1)
    } else {
        (lower.as_str(), 1)
    };
    let parsed: u64 =
        number.trim().parse().map_err(|_| MtdError::usage(format!("invalid size: {text}")))?;
    parsed.checked_mul(multiplier).ok_or_else(|| MtdError::usage("size is too large"))
}

pub fn parse_rate(text: &str) -> Result<u64, MtdError> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "0" || lower == "unlimited" || lower == "不限速" {
        return Ok(0);
    }
    let mut value = lower.as_str();
    let mut multiplier = 1u64;
    if let Some(rest) = value.strip_suffix("/s") {
        value = rest.trim();
    }
    if let Some(rest) = value.strip_suffix("bps") {
        value = rest.trim();
    }
    let (number, m) = if let Some(rest) = value.strip_suffix("gb") {
        (rest, 1024u64.pow(3))
    } else if let Some(rest) = value.strip_suffix("mb") {
        (rest, 1024u64.pow(2))
    } else if let Some(rest) = value.strip_suffix("kb") {
        (rest, 1024)
    } else if let Some(rest) = value.strip_suffix('g') {
        (rest, 1024u64.pow(3))
    } else if let Some(rest) = value.strip_suffix('m') {
        (rest, 1024u64.pow(2))
    } else if let Some(rest) = value.strip_suffix('k') {
        (rest, 1024)
    } else {
        (value, multiplier)
    };
    multiplier = m;
    let parsed: u64 =
        number.trim().parse().map_err(|_| MtdError::usage(format!("invalid rate: {text}")))?;
    parsed.checked_mul(multiplier).ok_or_else(|| MtdError::usage("rate is too large"))
}

pub fn validate_sha256(raw: Option<&str>) -> Result<Option<String>, MtdError> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let lower = value.to_ascii_lowercase();
    if lower.len() != 64 || !lower.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(MtdError::usage("SHA-256 must be exactly 64 hexadecimal characters"));
    }
    Ok(Some(lower))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_rates() {
        assert_eq!(parse_size("1MiB").unwrap(), 1024 * 1024);
        assert_eq!(parse_size("512K").unwrap(), 512 * 1024);
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert_eq!(parse_rate("2M").unwrap(), 2 * 1024 * 1024);
        assert_eq!(parse_rate("不限速").unwrap(), 0);
        assert!(parse_size("banana").is_err());
        assert!(parse_rate("-1M").is_err());
    }

    #[test]
    fn urls_stay_http_only() {
        assert_eq!(normalize_url(" https://example.com/a#x ").unwrap().as_str(), "https://example.com/a");
        assert_eq!(normalize_url("ftp://example.com/a").unwrap_err().code, "bad_url");
        assert!(validate_sha256(Some(&"A".repeat(64))).unwrap().is_some());
        assert!(validate_sha256(Some("abc")).is_err());
    }
}
