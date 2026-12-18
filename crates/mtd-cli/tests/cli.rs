use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

struct FileServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl FileServer {
    fn start(files: BTreeMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let files = Arc::new(files);
        let thread_stop = stop.clone();
        let join = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let files = files.clone();
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let Some(path) = read_path(&mut stream) else {
                                return;
                            };
                            let data = files.get(&path).cloned().unwrap_or_default();
                            if data.is_empty() && path != "/empty.bin" {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                return;
                            }
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\
                                 ETag: \"cli-fixture\"\r\nAccept-Ranges: none\r\n\
                                 Connection: close\r\n\r\n",
                                data.len()
                            );
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(&data);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            stop,
            join: Some(join),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

impl Drop for FileServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn read_path(stream: &mut TcpStream) -> Option<String> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
        let count = stream.read(&mut buffer).ok()?;
        if count == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    let text = String::from_utf8_lossy(&bytes);
    text.lines().next()?.split_whitespace().nth(1).map(str::to_string)
}

fn sample(length: usize, salt: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u32).wrapping_mul(31).wrapping_add(salt as u32) as u8)
        .collect()
}

fn mtd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mtd"))
}

fn run(args: &[&str]) -> Output {
    mtd()
        .args(args)
        .arg("--progress")
        .arg("never")
        .output()
        .expect("run mtd")
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout was not one JSON object: {error}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn single_download_emits_clean_json_and_exit_zero() {
    let mut files = BTreeMap::new();
    files.insert("/ok.bin".to_string(), sample(180 * 1024 + 3, 7));
    let server = FileServer::start(files);
    let directory = tempfile::tempdir().unwrap();
    let url = server.url("/ok.bin");
    let output = run(&[
        "--json",
        "--connections",
        "2",
        &url,
        "--dir",
        directory.path().to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let value = json(&output);
    assert_eq!(value["ok"], true);
    assert_eq!(value["status"], "downloaded");
    assert_eq!(value["bytes"], 180 * 1024 + 3);
    assert_eq!(value["range_supported"], false);
    assert!(value["sha256"].as_str().is_some_and(|text| text.len() == 64));
    let target = directory.path().join("ok.bin");
    assert_eq!(fs::read(&target).unwrap(), sample(180 * 1024 + 3, 7));
    assert!(!directory.path().join("ok.bin.part").exists());
}

#[test]
fn dry_run_probes_without_creating_the_target() {
    let mut files = BTreeMap::new();
    files.insert("/plan.bin".to_string(), sample(99_000, 2));
    let server = FileServer::start(files);
    let directory = tempfile::tempdir().unwrap();
    let output = run(&[
        "--json",
        "--dry-run",
        &server.url("/plan.bin"),
        "--dir",
        directory.path().to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(0));
    let value = json(&output);
    assert_eq!(value["status"], "dry_run");
    assert_eq!(value["plan"]["filename"], "plan.bin");
    assert_eq!(value["plan"]["total_bytes"], 99_000);
    assert!(!directory.path().join("plan.bin").exists());
    assert!(!directory.path().join("plan.bin.part").exists());
}

#[test]
fn conflict_policies_have_stable_exit_codes_and_keep_the_old_file() {
    let mut files = BTreeMap::new();
    files.insert("/repeat.txt".to_string(), sample(40_000, 11));
    let server = FileServer::start(files);
    let directory = tempfile::tempdir().unwrap();
    let url = server.url("/repeat.txt");
    let dir = directory.path().to_str().unwrap().to_string();
    let first = run(&["--json", &url, "--dir", &dir]);
    assert_eq!(first.status.code(), Some(0));
    let target = directory.path().join("repeat.txt");
    fs::write(&target, b"keep me").unwrap();

    let conflict = run(&["--json", &url, "--dir", &dir]);
    assert_eq!(conflict.status.code(), Some(5));
    assert_eq!(json(&conflict)["error"]["code"], "target_exists");
    assert_eq!(fs::read(&target).unwrap(), b"keep me");

    let renamed = run(&["--json", "--conflict", "rename", &url, "--dir", &dir]);
    assert_eq!(
        renamed.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&renamed.stderr)
    );
    let renamed_json = json(&renamed);
    let renamed_path = renamed_json["path"].as_str().unwrap();
    assert_ne!(renamed_path, target.to_str().unwrap());
    assert_eq!(fs::read(&target).unwrap(), b"keep me");
    assert_eq!(fs::read(renamed_path).unwrap(), sample(40_000, 11));

    let overwritten = run(&["--json", "--overwrite", &url, "--dir", &dir]);
    assert_eq!(overwritten.status.code(), Some(0));
    assert_eq!(fs::read(&target).unwrap(), sample(40_000, 11));
}

#[test]
fn batch_json_is_in_input_order_and_policy_skip_is_success() {
    let mut files = BTreeMap::new();
    files.insert("/a.bin".to_string(), sample(50_000, 3));
    files.insert("/b.bin".to_string(), sample(60_000, 5));
    let server = FileServer::start(files);
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().to_str().unwrap().to_string();
    let a = server.url("/a.bin");
    let b = server.url("/b.bin");
    fs::write(directory.path().join("a.bin"), b"old").unwrap();

    let output = run(&[
        "--json",
        "--conflict",
        "skip",
        "--jobs",
        "2",
        &a,
        &b,
        "--dir",
        &dir,
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = json(&output);
    assert_eq!(value["status"], "batch");
    assert_eq!(value["ok"], true);
    assert_eq!(value["urls"], 2);
    assert_eq!(value["succeeded"], 2);
    assert_eq!(value["failed"], 0);
    assert_eq!(value["skipped"], 0);
    assert_eq!(value["files"][0]["url"], a);
    assert_eq!(value["files"][1]["url"], b);
    assert_eq!(value["files"][0]["status"], "already_exists");
    assert_eq!(value["files"][1]["status"], "downloaded");
    assert_eq!(fs::read(directory.path().join("a.bin")).unwrap(), b"old");
    assert_eq!(fs::read(directory.path().join("b.bin")).unwrap(), sample(60_000, 5));
}

#[test]
fn usage_and_network_errors_are_structured() {
    let no_urls = run(&["--json"]);
    assert_eq!(no_urls.status.code(), Some(2));
    let value = json(&no_urls);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "usage");

    // Bind then drop a listener so the port is almost certainly closed.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let url = format!("http://{closed}/none.bin");
    let output = run(&[
        "--json",
        "--retries",
        "0",
        "--timeout",
        "2",
        &url,
        "--dir",
        directory.path().to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = json(&output);
    assert_eq!(value["ok"], false);
    // A dropped listener can produce either an immediate refusal or a
    // connect timeout depending on the OS/network stack; both are network
    // failures and must carry a structured error object.
    assert!(
        matches!(
            value["error"]["code"].as_str(),
            Some("network_error" | "timeout")
        ),
        "unexpected network error: {value}"
    );
    assert!(!directory.path().join("none.bin").exists());
}

#[test]
fn clean_removes_only_intermediate_artifacts() {
    let server = FileServer::start(BTreeMap::new());
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("clean.bin");
    let part = directory.path().join("clean.bin.part");
    let state = directory.path().join("clean.bin.part.json");
    let state_tmp = directory.path().join("clean.bin.part.json.tmp");
    fs::write(&target, b"finished").unwrap();
    fs::write(&part, b"partial").unwrap();
    fs::write(&state, b"{}").unwrap();
    fs::write(&state_tmp, b"{}").unwrap();
    let output = run(&[
        "--json",
        "--clean",
        &server.url("/clean.bin"),
        "--dir",
        directory.path().to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = json(&output);
    assert_eq!(value["status"], "cleaned");
    assert_eq!(value["removed"].as_array().unwrap().len(), 3);
    assert_eq!(fs::read(&target).unwrap(), b"finished");
    assert!(!part.exists() && !state.exists() && !state_tmp.exists());
}
