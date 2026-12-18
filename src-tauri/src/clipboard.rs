use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};

use crate::manager::Manager;

/// Extract plain http(s) URLs from arbitrary clipboard text. This never writes
/// clipboard contents to disk; only the URL list is emitted to the UI.
pub fn extract_urls(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    for raw in text.split_whitespace() {
        // Copying from Chinese prose often leaves a full-width comma attached to
        // the URL ("…/a.zip，下一个"). Stop at that delimiter before parsing so
        // the following prose is not percent-encoded into the path. Percent-
        // encoded URLs are untouched because their delimiter is ASCII `%EF…`.
        let candidate = raw
            .split(|ch: char| {
                matches!(
                    ch,
                    '，' | '。'
                        | '；'
                        | '！'
                        | '？'
                        | '、'
                        | '（'
                        | '）'
                        | '【'
                        | '】'
                        | '《'
                        | '》'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '“'
                        | '”'
                        | '‘'
                        | '’'
                )
            })
            .next()
            .unwrap_or(raw)
            .trim_matches(|ch: char| {
                matches!(ch, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '，' | '。')
            })
            .trim_end_matches([',', '.', ';', ':', '!', '?', '，', '。', '；']);
        let Ok(url) = url::Url::parse(candidate) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            continue;
        }
        let normalized = url.to_string();
        if seen.insert(normalized.clone()) {
            urls.push(normalized);
            if urls.len() >= 20 {
                break;
            }
        }
    }
    urls
}

/// Poll the clipboard for newly copied links. The full clipboard text is only
/// held in this thread's memory and only URLs are sent to the WebView.
pub fn start(app: AppHandle, manager: Arc<Manager>) {
    std::thread::spawn(move || {
        let mut clipboard = loop {
            match arboard::Clipboard::new() {
                Ok(clipboard) => break clipboard,
                Err(error) => {
                    eprintln!("mtd: clipboard is unavailable: {error}");
                    if manager.is_shutting_down() {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        };
        let mut last_seen = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(800));
            if manager.is_shutting_down() {
                break;
            }
            if !manager.current_settings().clipboard_watch {
                last_seen.clear();
                continue;
            }
            let text = match clipboard.get_text() {
                Ok(text) => text,
                Err(_) => continue,
            };
            if text == last_seen {
                continue;
            }
            last_seen = text.clone();
            let urls = extract_urls(&text);
            if urls.is_empty() {
                continue;
            }
            let _ = app.emit("clipboard-links", serde_json::json!({ "urls": urls }));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_http_links_and_ignores_noise() {
        let text = "看看这个：\nhttps://example.com/a.zip，还有一个 http://example.org/b?x=1 。\nftp://ignored.test/c https://example.com/a.zip";
        assert_eq!(extract_urls(text), vec!["https://example.com/a.zip", "http://example.org/b?x=1"]);
    }
}
