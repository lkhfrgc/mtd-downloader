use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

const HOST_NAME: &str = "com.mtd.downloader";
const EXTENSION_ID: &str = "cggnkfpmjjcimhmpgippcffkfdgfkmoh";
const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

fn data_dir() -> Result<PathBuf, String> {
    if let Some(explicit) = std::env::var_os("MTD_DATA_DIR") {
        return Ok(PathBuf::from(explicit));
    }
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA is unavailable; MTD desktop is required".to_string())?;
    Ok(PathBuf::from(local).join("MultithreadDownload"))
}

fn read_native_message<R: Read>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut length = [0u8; 4];
    match reader.read_exact(&mut length) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "native message is too large"));
    }
    let mut bytes = vec![0u8; length];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn write_native_message<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    let bytes =
        serde_json::to_vec(value).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn tcp_request(message: Value) -> Result<Value, String> {
    let directory = data_dir()?;
    let port = fs::read_to_string(directory.join("capture.port"))
        .map_err(|_| "MTD 桌面版未运行，或浏览器接管尚未初始化。请先启动 MTD。".to_string())?;
    let port: u16 = port.trim().parse().map_err(|_| "浏览器接管端口文件内容无效。".to_string())?;
    let token = fs::read_to_string(directory.join("capture.token"))
        .map_err(|_| "浏览器接管令牌不存在，请重新启动 MTD。".to_string())?;
    let token = token.trim().to_string();
    let mut payload = message;
    if let Value::Object(map) = &mut payload {
        map.insert("token".into(), Value::String(token));
    } else {
        return Err("invalid bridge request".into());
    }

    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(1500))
        .map_err(|_| "无法连接 MTD 桌面版。请确认应用正在运行。".to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut bytes = serde_json::to_vec(&payload).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    stream.write_all(&bytes).map_err(|_| "无法把下载请求发送给 MTD。".to_string())?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).map_err(|_| "MTD 没有及时回应下载请求。".to_string())?;
    serde_json::from_slice(&reply).map_err(|_| "MTD 返回了无法识别的响应。".to_string())
}

fn forward(message: &Value) -> Value {
    let message_type = message.get("type").and_then(Value::as_str).unwrap_or("ping");
    let request = match message_type {
        "ping" | "status" => json!({ "action": "ping" }),
        "capture" | "download" => {
            let mut request = serde_json::Map::new();
            request.insert("action".into(), Value::String("capture".into()));
            for field in ["url", "cookies", "referrer", "userAgent", "queueId"] {
                if let Some(value) = message.get(field) {
                    if !value.is_null() {
                        request.insert(field.into(), value.clone());
                    }
                }
            }
            Value::Object(request)
        }
        _ => {
            return json!({ "ok": false, "error": "不支持的操作。" });
        }
    };
    match tcp_request(request) {
        Ok(response) => response,
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

fn serve_native_messaging() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    while let Some(message) = read_native_message(&mut reader)? {
        let response = forward(&message);
        write_native_message(&mut writer, &response)?;
    }
    Ok(())
}

fn valid_extension_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|ch| ('a'..='p').contains(&ch))
}

fn registry_key(browser: &str) -> String {
    match browser {
        "edge" => format!("HKCU\\Software\\Microsoft\\Edge\\NativeMessagingHosts\\{HOST_NAME}"),
        _ => format!("HKCU\\Software\\Google\\Chrome\\NativeMessagingHosts\\{HOST_NAME}"),
    }
}

fn register(extension_id: &str) -> Result<(), String> {
    if !valid_extension_id(extension_id) {
        return Err("extension id must contain exactly 32 characters from a-p".into());
    }
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("cannot locate mtd-bridge.exe: {error}"))?;
    let manifest = executable
        .parent()
        .ok_or_else(|| "mtd-bridge.exe has no parent directory".to_string())?
        .join("com.mtd.downloader.json");
    let document = json!({
        "name": HOST_NAME,
        "description": "MTD native download bridge",
        "path": executable.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{extension_id}/")]
    });
    fs::write(&manifest, serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?)
        .map_err(|error| format!("cannot write native host manifest: {error}"))?;
    for browser in ["edge", "chrome"] {
        let status = Command::new("reg.exe")
            .args([
                "add",
                &registry_key(browser),
                "/ve",
                "/t",
                "REG_SZ",
                "/d",
                &manifest.to_string_lossy(),
                "/f",
            ])
            .status()
            .map_err(|error| format!("cannot run reg.exe: {error}"))?;
        if !status.success() {
            return Err(format!("cannot register the {browser} native host"));
        }
    }
    Ok(())
}

fn unregister() -> Result<(), String> {
    for browser in ["edge", "chrome"] {
        let _ = Command::new("reg.exe").args(["delete", &registry_key(browser), "/f"]).output();
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(parent) = executable.parent() {
            let _ = fs::remove_file(parent.join("com.mtd.downloader.json"));
        }
    }
    Ok(())
}

fn print_usage() {
    println!(
        "mtd-bridge {}\n\nUSAGE:\n  mtd-bridge                 native messaging host (used by the browser)\n  mtd-bridge register [ID]   register the Chrome/Edge native host for the current user\n  mtd-bridge unregister      remove those registry entries\n  mtd-bridge --version",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        None => serve_native_messaging().map_err(|error| error.to_string()),
        Some("register") => register(args.get(1).map(String::as_str).unwrap_or(EXTENSION_ID)),
        Some("unregister") => unregister(),
        Some("--version" | "-V") => {
            println!("mtd-bridge {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h") => {
            print_usage();
            Ok(())
        }
        Some(_) => {
            print_usage();
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("mtd-bridge: {error}");
        std::process::exit(1);
    }
}
