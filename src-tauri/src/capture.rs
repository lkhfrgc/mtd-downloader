use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use uuid::Uuid;

use crate::manager::Manager;
use crate::models::AddTasksRequest;

fn token_path() -> std::path::PathBuf {
    mtd_core::data_root().join("capture.token")
}

fn port_path() -> std::path::PathBuf {
    mtd_core::data_root().join("capture.port")
}

fn response_error(message: impl Into<String>) -> Value {
    json!({ "ok": false, "error": message.into() })
}

fn handle_request(manager: &Arc<Manager>, token: &str, request: &Value) -> Value {
    if request.get("token").and_then(Value::as_str) != Some(token) {
        return response_error("unauthorized");
    }
    let action = request.get("action").and_then(Value::as_str).unwrap_or_default();
    let settings = manager.current_settings();
    match action {
        "ping" => json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "enabled": settings.browser_capture
        }),
        "status" => json!({ "ok": true, "enabled": settings.browser_capture }),
        "set_enabled" => {
            let enabled = request.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            let mut next = settings;
            next.browser_capture = enabled;
            match manager.update_settings(next) {
                Ok(saved) => json!({ "ok": true, "enabled": saved.browser_capture }),
                Err(error) => response_error(error),
            }
        }
        "capture" => {
            if !settings.browser_capture {
                return response_error("browser capture is disabled in MTD");
            }
            let Some(url) = request.get("url").and_then(Value::as_str) else {
                return response_error("missing url");
            };
            let mut header_lines = Vec::new();
            for (field, header) in
                [("cookies", "Cookie"), ("referrer", "Referer"), ("userAgent", "User-Agent")]
            {
                if let Some(value) = request
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    // Header values must stay on one line.
                    let value = value.replace(['\r', '\n'], " ");
                    header_lines.push(format!("{header}: {value}"));
                }
            }
            let queue_id = request.get("queueId").and_then(Value::as_str).map(str::to_string);
            let task = AddTasksRequest {
                urls: vec![url.to_string()],
                directory: String::new(),
                connections: None,
                adaptive: None,
                limit_rate: None,
                overwrite: None,
                conflict: None,
                headers: if header_lines.is_empty() { None } else { Some(header_lines.join("\n")) },
                sha256: None,
                queue_id,
                auto_category: None,
            };
            match manager.add_tasks(task) {
                Ok(added) => json!({
                    "ok": true,
                    "added": added.len(),
                    "ids": added.iter().map(|task| task.id.clone()).collect::<Vec<_>>()
                }),
                Err(error) => response_error(error),
            }
        }
        _ => response_error("unknown action"),
    }
}

fn serve_connection(mut stream: TcpStream, manager: &Arc<Manager>, token: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.contains(&b'\n') {
                    break;
                }
                if buffer.len() > 256 * 1024 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    let request = serde_json::from_slice::<Value>(&buffer);
    let response = match request {
        Ok(request) => handle_request(manager, token, &request),
        Err(_) => response_error("invalid json"),
    };
    let mut bytes = response.to_string().into_bytes();
    bytes.push(b'\n');
    let _ = stream.write_all(&bytes);
    let _ = stream.flush();
}

/// Start the loopback-only endpoint used by the native-host bridge. The random
/// token is stored in the user's application data directory and is never sent
/// to extension content scripts.
pub fn start(manager: Arc<Manager>) {
    let directory = mtd_core::data_root();
    if let Err(error) = std::fs::create_dir_all(&directory) {
        eprintln!("mtd: cannot create capture data directory: {error}");
        return;
    }
    let token = Uuid::new_v4().to_string();
    if let Err(error) = std::fs::write(token_path(), &token) {
        eprintln!("mtd: cannot write capture token: {error}");
        return;
    }
    let listener = match TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("mtd: cannot bind capture endpoint: {error}");
            return;
        }
    };
    let port = match listener.local_addr() {
        Ok(address) => address.port(),
        Err(error) => {
            eprintln!("mtd: cannot read capture endpoint address: {error}");
            return;
        }
    };
    if let Err(error) = std::fs::write(port_path(), port.to_string()) {
        eprintln!("mtd: cannot write capture port: {error}");
        return;
    }
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let manager = manager.clone();
                    let token = token.clone();
                    std::thread::spawn(move || serve_connection(stream, &manager, &token));
                }
                Err(error) => eprintln!("mtd: capture accept failed: {error}"),
            }
        }
    });
}
