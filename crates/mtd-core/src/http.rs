use crate::api::ProbeResult;
use crate::error::{reqwest_error, MtdError};
use crate::paths::choose_filename;
use crate::validate::normalize_url;
use crate::{user_agent_default, DownloadSpec};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, AUTHORIZATION, COOKIE, LOCATION,
    PROXY_AUTHORIZATION, RANGE, REFERER, USER_AGENT,
};
use reqwest::{Client, Response, StatusCode};
use std::time::Duration;
use url::Url;

#[derive(Clone)]
pub(crate) struct HttpContext {
    pub client: Client,
    pub headers: HeaderMap,
    pub final_url: Url,
}

pub(crate) struct Followed {
    pub response: Response,
    pub final_url: Url,
    pub headers: HeaderMap,
}

fn is_local_host(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]"))
}

pub(crate) fn build_client(spec: &DownloadSpec, url: &Url) -> Result<Client, MtdError> {
    let timeout_secs =
        if spec.timeout_secs.is_finite() { spec.timeout_secs.clamp(1.0, 600.0) } else { 30.0 };
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs_f64(timeout_secs.min(30.0)))
        .read_timeout(Duration::from_secs_f64(timeout_secs))
        .pool_max_idle_per_host(64);
    if spec.insecure {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if is_local_host(url) {
        builder = builder.no_proxy();
    } else if let Some(proxy) = spec.proxy.as_deref().filter(|proxy| !proxy.trim().is_empty()) {
        let configured = reqwest::Proxy::all(proxy)
            .map_err(|error| MtdError::usage(format!("invalid proxy {proxy:?}: {error}")))?;
        builder = builder.proxy(configured);
    }
    builder.build().map_err(|error| MtdError::usage(format!("cannot build HTTP client: {error}")))
}

fn build_headers(spec: &DownloadSpec) -> Result<HeaderMap, MtdError> {
    let mut headers = HeaderMap::new();
    for (name, value) in &spec.headers {
        let parsed_name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|error| MtdError::usage(format!("invalid request header name {name:?}: {error}")))?;
        let parsed_value = HeaderValue::from_str(value.trim()).map_err(|error| {
            MtdError::usage(format!("invalid request header value for {name}: {error}"))
        })?;
        headers.insert(parsed_name, parsed_value);
    }
    let agent = spec.user_agent.as_deref().unwrap_or(user_agent_default());
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(agent).map_err(|error| MtdError::usage(error.to_string()))?,
    );
    if let Some(referer) = spec.referer.as_deref().filter(|value| !value.trim().is_empty()) {
        headers.insert(
            REFERER,
            HeaderValue::from_str(referer.trim())
                .map_err(|error| MtdError::usage(format!("invalid referer: {error}")))?,
        );
    }
    // Byte offsets only mean the original representation. If a server encodes
    // anyway, transfer rejects it instead of writing compressed bytes into a
    // sparse file at offsets from the decoded representation.
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    Ok(headers)
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

fn strip_sensitive(headers: &mut HeaderMap) {
    for name in [AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION] {
        headers.remove(name);
    }
}

fn encode_header_value(value: &str, label: &str) -> Result<HeaderValue, MtdError> {
    HeaderValue::from_str(value).map_err(|error| MtdError::usage(format!("invalid {label}: {error}")))
}

/// GET with manual redirect handling so credentials never cross an origin
/// boundary. The request always asks for identity encoding. `Range` is injected
/// here rather than by callers, so user headers cannot accidentally replace it.
pub(crate) async fn get_followed(
    ctx: &HttpContext,
    range: Option<(u64, u64)>,
) -> Result<Followed, MtdError> {
    let mut current = ctx.final_url.clone();
    let mut headers = ctx.headers.clone();
    headers.remove(RANGE);
    if let Some((start, end)) = range {
        headers.insert(RANGE, encode_header_value(&format!("bytes={start}-{end}"), "range")?);
    }
    for hop in 0..=10 {
        let response = ctx
            .client
            .get(current.clone())
            .headers(headers.clone())
            .send()
            .await
            .map_err(|error| reqwest_error("request failed", error))?;
        if response.status().is_redirection() {
            if hop == 10 {
                return Err(MtdError::new("http_error", "too many redirects (more than 10)"));
            }
            let Some(location) = response.headers().get(LOCATION).and_then(|value| value.to_str().ok())
            else {
                return Err(MtdError::new(
                    "http_error",
                    format!("redirect {} has no Location header", response.status()),
                ));
            };
            let next = current.join(location).map_err(|error| {
                MtdError::new("http_error", format!("invalid redirect location: {error}"))
            })?;
            let next = normalize_url(next.as_str())?;
            if !same_origin(&current, &next) {
                strip_sensitive(&mut headers);
            }
            current = next;
            continue;
        }
        return Ok(Followed { response, final_url: current, headers });
    }
    unreachable!("redirect loop returns on the final hop")
}

pub(crate) fn retryable_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::INTERNAL_SERVER_ERROR
        || status == StatusCode::BAD_GATEWAY
        || status == StatusCode::SERVICE_UNAVAILABLE
        || status == StatusCode::GATEWAY_TIMEOUT
}

pub(crate) fn retry_after_secs(headers: &HeaderMap) -> Option<f64> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(seconds as f64);
    }
    httpdate::parse_http_date(raw)
        .ok()
        .and_then(|date| date.duration_since(std::time::SystemTime::now()).ok())
        .map(|duration| duration.as_secs_f64())
}

pub(crate) fn status_error(response: &Response) -> MtdError {
    let status = response.status();
    let mut message = format!("HTTP {} {}", status.as_u16(), status.canonical_reason().unwrap_or(""));
    if let Some(server) =
        response.headers().get(reqwest::header::SERVER).and_then(|value| value.to_str().ok())
    {
        message.push_str(&format!(" (server: {server})"));
    }
    match status {
        StatusCode::UNAUTHORIZED => MtdError::hinted(
            "http_error",
            message,
            "authentication is required; add a valid Authorization or Cookie header, or sign in to the source again",
        ),
        StatusCode::FORBIDDEN => MtdError::hinted(
            "http_error",
            message,
            "the server refused access; the URL may have expired, or it may require a Referer/Cookie",
        ),
        StatusCode::NOT_FOUND | StatusCode::GONE => MtdError::hinted(
            "http_error",
            message,
            "the file is not at this URL; it may have moved or expired",
        ),
        StatusCode::METHOD_NOT_ALLOWED => MtdError::new("http_error", message),
        _ => MtdError::new("http_error", message),
    }
}

pub(crate) fn parse_content_range(value: &str) -> Option<(Option<u64>, Option<u64>, Option<u64>)> {
    let value = value.trim();
    let rest = value.strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let total = if total.trim() == "*" { None } else { Some(total.trim().parse::<u64>().ok()?) };
    if range.trim() == "*" {
        return Some((None, None, total));
    }
    let (start, end) = range.split_once('-')?;
    Some((start.trim().parse().ok(), end.trim().parse().ok(), total))
}

pub(crate) fn has_unsupported_encoding(response: &Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            !value.is_empty() && value != "identity"
        })
        .unwrap_or(false)
}

fn header_string(response: &Response, name: HeaderName) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn sleep_before_retry(attempt: u32, retry_after: Option<f64>) {
    let base = retry_after.unwrap_or_else(|| 0.25 * 2u32.pow(attempt.min(5)) as f64).clamp(0.05, 30.0);
    // Deterministic-ish jitter for the probe only; transfer has a cancellation-aware wait.
    let jitter = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0)
        % 100) as f64
        / 1000.0;
    std::thread::sleep(Duration::from_secs_f64(base + jitter));
}

/// Probe with `GET Range: bytes=0-0`; this avoids HEAD-unsupported servers and
/// confirms in one response whether byte ranges are actually honored. A 200
/// answer means "ignore ranges, use single stream"; an unverifiable 206 with
/// an unknown total is treated the same way.
pub(crate) async fn probe_inner(spec: &DownloadSpec) -> Result<(ProbeResult, HttpContext), MtdError> {
    let url = normalize_url(&spec.url)?;
    let client = build_client(spec, &url)?;
    let headers = build_headers(spec)?;
    let mut ctx = HttpContext { client, headers, final_url: url.clone() };
    let attempts = spec.retries.clamp(0, 6) + 1;
    let mut attempt = 0u32;

    let result = loop {
        match get_followed(&ctx, Some((0, 0))).await {
            Ok(followed) => {
                let status = followed.response.status();
                if retryable_status(status) && attempt + 1 < attempts {
                    let wait = retry_after_secs(followed.response.headers());
                    attempt += 1;
                    tokio::time::sleep(Duration::from_secs_f64(
                        wait.unwrap_or_else(|| 0.25 * 2u32.pow(attempt.min(5)) as f64).clamp(0.05, 30.0),
                    ))
                    .await;
                    continue;
                }
                if !status.is_success() && status != StatusCode::RANGE_NOT_SATISFIABLE {
                    break Err(status_error(&followed.response));
                }
                if has_unsupported_encoding(&followed.response) {
                    break Err(MtdError::new(
                        "probe_failed",
                        "server applied an unexpected Content-Encoding; safe byte-range downloads require identity encoding",
                    ));
                }
                let etag = header_string(&followed.response, reqwest::header::ETAG);
                let last_modified = header_string(&followed.response, reqwest::header::LAST_MODIFIED);
                let content_disposition =
                    header_string(&followed.response, reqwest::header::CONTENT_DISPOSITION);
                let content_type = header_string(&followed.response, reqwest::header::CONTENT_TYPE);
                let content_length = followed
                    .response
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<u64>().ok());

                let (supports_range, total_size) = if status == StatusCode::PARTIAL_CONTENT {
                    let Some((Some(start), Some(end), total)) = followed
                        .response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|value| value.to_str().ok())
                        .and_then(parse_content_range)
                    else {
                        break Err(MtdError::new(
                            "probe_failed",
                            "server returned 206 without a valid Content-Range header",
                        ));
                    };
                    if start != 0 || end < start {
                        break Err(MtdError::new("probe_failed", "server returned an invalid byte range"));
                    }
                    (total.is_some(), total)
                } else if status == StatusCode::RANGE_NOT_SATISFIABLE {
                    let empty = followed
                        .response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|value| value.to_str().ok())
                        .and_then(parse_content_range)
                        .is_some_and(|(_, _, total)| total == Some(0));
                    if !empty {
                        break Err(status_error(&followed.response));
                    }
                    (true, Some(0))
                } else {
                    // 200: the server ignored Range and returned the whole representation.
                    (false, content_length)
                };

                let chosen = choose_filename(
                    spec.file_name.as_deref(),
                    content_disposition.as_deref(),
                    &followed.final_url,
                );
                let warnings = vec![format!(
                    "{} request{} finalized at {}",
                    followed.response.status().as_u16(),
                    if followed.final_url != url { " after redirect" } else { "" },
                    followed.final_url
                )];
                let probe = ProbeResult {
                    url: url.to_string(),
                    final_url: followed.final_url.to_string(),
                    filename: chosen,
                    total_size,
                    supports_range,
                    etag,
                    last_modified,
                    content_disposition,
                    content_type,
                    warnings: warnings
                        .into_iter()
                        .filter(|line| !line.starts_with("206 request"))
                        .collect(),
                };
                ctx.final_url = followed.final_url;
                ctx.headers = followed.headers;
                break Ok((probe, ctx));
            }
            Err(error) if MtdError::is_retryable_code(&error.code) && attempt + 1 < attempts => {
                attempt += 1;
                tokio::time::sleep(Duration::from_secs_f64(0.25 * 2u32.pow(attempt.min(5)) as f64)).await;
                continue;
            }
            Err(error) => break Err(error),
        }
    };
    // Probe never needs the response body after headers. Dropping the response
    // closes the stream before this function returns.
    let _ = sleep_before_retry;
    result
}

/// A fallback for callers that only need HTTP context after a completed probe.
pub(crate) fn probe_headers_for_display(ctx: &HttpContext) -> Vec<String> {
    ctx.headers
        .keys()
        .map(|name| name.as_str().to_string())
        .filter(|name| !matches!(name.as_str(), "authorization" | "cookie" | "proxy-authorization"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_parse_strictly() {
        assert_eq!(parse_content_range("bytes 0-0/123"), Some((Some(0), Some(0), Some(123))));
        assert_eq!(parse_content_range("bytes */0"), Some((None, None, Some(0))));
        assert_eq!(parse_content_range("bytes 0-9/*"), Some((Some(0), Some(9), None)));
        assert_eq!(parse_content_range("nonsense"), None);
    }

    #[test]
    fn redirect_origin_rules() {
        let a = Url::parse("https://example.com:443/a").unwrap();
        let b = Url::parse("https://example.com/b").unwrap();
        let c = Url::parse("http://example.com/b").unwrap();
        assert!(same_origin(&a, &b));
        assert!(!same_origin(&a, &c));
    }
}
