//! End-to-end engine tests against a deliberately small real HTTP server.
//!
//! The server is blocking on purpose: it exercises the actual Tokio/reqwest
//! path rather than a mock. Each response carries `Connection: close`, which
//! keeps the fixture simple enough to audit.

use mtd_core::{spawn_download, ConflictPolicy, DownloadEvent, DownloadSpec, RunOptions};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;

const ETAG: &str = "\"integration-v1\"";
const LAST_MODIFIED: &str = "Mon, 01 Jan 2024 00:00:00 GMT";

#[derive(Clone, Debug)]
struct Request {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    fn request_range(&self, total: u64) -> Option<(u64, u64)> {
        let value = self.header("range")?.trim().strip_prefix("bytes=")?;
        let (start, end) = value.split_once('-')?;
        let start: u64 = start.parse().ok()?;
        if total == 0 || start >= total {
            return None;
        }
        let end = if end.is_empty() { total - 1 } else { end.parse::<u64>().ok()?.min(total - 1) };
        (end >= start).then_some((start, end))
    }
}

type Handler = dyn Fn(Request, &mut TcpStream, usize) + Send + Sync + 'static;

struct TestServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl TestServer {
    fn start(handler: impl Fn(Request, &mut TcpStream, usize) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        listener.set_nonblocking(true).expect("nonblocking listener");
        let addr = listener.local_addr().expect("test server address");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let counter = Arc::new(AtomicUsize::new(0));

        let join = {
            let stop = stop.clone();
            let requests = requests.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let index = counter.fetch_add(1, Ordering::SeqCst);
                            let handler = handler.clone();
                            let requests = requests.clone();
                            thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                                let Some(request) = read_request(&mut stream) else {
                                    return;
                                };
                                requests.lock().unwrap().push(request.clone());
                                handler(request, &mut stream, index);
                            });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Self { addr, stop, join: Some(join), requests }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
        }
        if bytes.len() > 64 * 1024 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut headers = BTreeMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    Some(Request { method, path, headers })
}

fn common_headers(content_length: u64, range: Option<(u64, u64)>, total: u64) -> String {
    let mut head = format!(
        "Content-Length: {content_length}\r\nConnection: close\r\n\
         ETag: {ETAG}\r\nLast-Modified: {LAST_MODIFIED}\r\nAccept-Ranges: bytes\r\n"
    );
    if let Some((start, end)) = range {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
    }
    head
}

fn send_head(stream: &mut TcpStream, status: &str, headers: &str) {
    let _ = stream.write_all(format!("HTTP/1.1 {status}\r\n{headers}\r\n").as_bytes());
}

fn send_full(stream: &mut TcpStream, request: &Request, data: &[u8], throttle: Option<Duration>) {
    let _ = request;
    let headers = common_headers(data.len() as u64, None, data.len() as u64);
    send_head(stream, "200 OK", &headers);
    write_body(stream, data, throttle);
}

fn send_range(stream: &mut TcpStream, request: &Request, data: &[u8], throttle: Option<Duration>) {
    let range = request.request_range(data.len() as u64);
    match range {
        Some((start, end)) => {
            let body = &data[start as usize..=end as usize];
            let headers = common_headers(body.len() as u64, Some((start, end)), data.len() as u64);
            send_head(stream, "206 Partial Content", &headers);
            write_body(stream, body, throttle);
        }
        None => send_full(stream, request, data, throttle),
    }
}

fn write_body(stream: &mut TcpStream, body: &[u8], throttle: Option<Duration>) {
    match throttle {
        None => {
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
        Some(delay) => {
            for piece in body.chunks(16 * 1024) {
                if stream.write_all(piece).is_err() || stream.flush().is_err() {
                    break;
                }
                thread::sleep(delay);
            }
        }
    }
}

fn sample_bytes(length: usize) -> Vec<u8> {
    let mut state = 0x1234_5678_9abc_def0_u64;
    let mut output = Vec::with_capacity(length);
    while output.len() < length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        output.extend_from_slice(&state.to_le_bytes());
    }
    output.truncate(length);
    output
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn spec_for(url: &str, directory: &TempDir) -> DownloadSpec {
    let mut spec = DownloadSpec::new(url, directory.path());
    spec.connections = 4;
    spec.min_chunk_size = 64 * 1024;
    spec.retries = 3;
    spec
}

fn final_path(directory: &TempDir, name: &str) -> PathBuf {
    directory.path().join(name)
}

fn assert_no_intermediate_state(target: &Path) {
    let with_suffix = |suffix: &str| {
        let mut name = target.as_os_str().to_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };
    assert!(!with_suffix(".part").exists(), "part file was not cleaned");
    assert!(!with_suffix(".part.json").exists(), "state file was not cleaned");
    assert!(!with_suffix(".part.json.tmp").exists(), "state temp file was not cleaned");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_ranges_produce_exact_bytes_and_digest() {
    let data = Arc::new(sample_bytes(700 * 1024 + 37));
    let served = data.clone();
    let server = TestServer::start(move |request, stream, _| {
        send_range(stream, &request, &served, None);
    });
    let directory = tempfile::tempdir().unwrap();
    let mut spec = spec_for(&server.url("/blob.bin"), &directory);
    spec.adaptive = true;
    let mut handle = spawn_download(spec, RunOptions::default());
    let mut events = handle.subscribe();
    let progress_task = tokio::spawn(async move {
        let mut highest = 0_u64;
        while let Ok(event) = events.recv().await {
            if let DownloadEvent::Progress { progress } = event {
                assert!(
                    progress.done >= highest,
                    "progress went backwards: {} after {highest}",
                    progress.done
                );
                highest = progress.done;
            }
        }
    });
    let result = timeout(Duration::from_secs(20), handle.wait()).await.expect("download timed out");
    progress_task.abort();
    assert!(result.ok, "download failed: {:?}", result.error);
    assert_eq!(result.bytes, data.len() as u64);
    assert_eq!(result.total_bytes, Some(data.len() as u64));
    assert_eq!(result.range_supported, Some(true));
    assert!(result.resumed_from_bytes == 0);
    let path = PathBuf::from(result.path.as_ref().expect("result path"));
    assert_eq!(path, final_path(&directory, "blob.bin"));
    assert_eq!(fs::read(&path).unwrap(), *data);
    assert_eq!(result.sha256.as_deref(), Some(sha256_hex(&data).as_str()));
    assert!(server.request_count() >= 2, "expected a probe and range requests");
    assert_no_intermediate_state(&path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn progress_events_report_each_real_range_and_its_completion() {
    let data = Arc::new(sample_bytes(700 * 1024 + 37));
    let served = data.clone();
    let server = TestServer::start(move |request, stream, _| {
        send_range(stream, &request, &served, Some(Duration::from_millis(40)));
    });
    let directory = tempfile::tempdir().unwrap();
    let mut spec = spec_for(&server.url("/segment-progress.bin"), &directory);
    spec.adaptive = false;
    let mut handle = spawn_download(spec, RunOptions::default());
    let mut events = handle.subscribe();
    let total = data.len() as u64;
    let observed_partial = Arc::new(AtomicBool::new(false));
    let observed_partial_clone = Arc::clone(&observed_partial);

    let watcher = tokio::spawn(async move {
        let mut saw_ranges = false;
        while let Ok(event) = events.recv().await {
            let DownloadEvent::Progress { progress } = event else {
                continue;
            };
            assert_eq!(
                progress.segment_progress.len(),
                progress.segments,
                "progress must describe every planned range"
            );
            assert_eq!(progress.segment_progress.len(), 4, "fixed plan should keep four ranges");
            let mut position = 0;
            let mut done = 0;
            for range in &progress.segment_progress {
                assert_eq!(range.start, position, "ranges must be ordered and contiguous");
                assert!(range.end > range.start, "range must be non-empty");
                assert!(range.done <= range.end - range.start, "done cannot exceed the range");
                position = range.end;
                done += range.done;
            }
            assert_eq!(position, total, "ranges must cover the complete file");
            assert_eq!(done, progress.done, "segment progress must sum to overall progress");
            saw_ranges = true;
            if progress.done > 0 {
                observed_partial_clone.store(true, Ordering::SeqCst);
            }
        }
        assert!(saw_ranges, "download emitted no progress event");
    });

    let result = timeout(Duration::from_secs(20), handle.wait()).await.expect("download timed out");
    watcher.await.expect("progress watcher failed");
    assert!(result.ok, "download failed: {:?}", result.error);
    assert!(
        observed_partial.load(Ordering::SeqCst),
        "expected at least one partial progress update with range detail"
    );
    assert_eq!(fs::read(final_path(&directory, "segment-progress.bin")).unwrap(), *data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_then_legacy_state_resumes_to_the_same_file() {
    let data = Arc::new(sample_bytes(2 * 1024 * 1024 + 333));
    let served = data.clone();
    let server = TestServer::start(move |request, stream, _| {
        send_range(stream, &request, &served, Some(Duration::from_millis(30)));
    });
    let directory = tempfile::tempdir().unwrap();
    let url = server.url("/resume.bin");
    let mut spec = spec_for(&url, &directory);
    spec.adaptive = false;
    let mut handle = spawn_download(spec.clone(), RunOptions::default());
    let mut events = handle.subscribe();
    let control = handle.control();
    let waiter = tokio::spawn(async move { handle.wait().await });

    let paused = loop {
        match timeout(Duration::from_secs(15), events.recv())
            .await
            .expect("no progress before timeout")
            .expect("event channel closed")
        {
            DownloadEvent::Progress { progress } if progress.done >= 96 * 1024 => {
                control.pause();
                break timeout(Duration::from_secs(20), waiter)
                    .await
                    .expect("pause timed out")
                    .expect("download task panicked");
            }
            _ => continue,
        }
    };
    assert_eq!(paused.status, "paused", "wrong pause result: {:?}", paused.error);
    assert!(!paused.ok);
    assert!(paused.bytes > 0 && paused.bytes < data.len() as u64);
    let target = final_path(&directory, "resume.bin");
    assert!(!target.exists(), "final file must not exist after a pause");
    let state_path = directory.path().join("resume.bin.part.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).expect("checkpoint exists")).unwrap();
    assert_eq!(state["version"], 2);
    // Emulate the v1 state written by the old Python downloader. The reader
    // must accept version 1 with the current layout and resume it.
    state["version"] = serde_json::Value::from(1);
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let second = spawn_download(spec, RunOptions::default()).wait();
    let result = timeout(Duration::from_secs(30), second).await.expect("resume timed out");
    assert!(result.ok, "resume failed: {:?}", result.error);
    assert!(result.resumed_from_bytes > 0, "expected the v1 checkpoint to contribute bytes");
    assert_eq!(result.bytes, data.len() as u64);
    assert_eq!(fs::read(&target).unwrap(), *data);
    assert_eq!(result.sha256.as_deref(), Some(sha256_hex(&data).as_str()));
    assert_no_intermediate_state(&target);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rename_conflict_resumes_its_own_checkpoint_without_renaming() {
    let data = Arc::new(sample_bytes(1024 * 1024 + 111));
    let served = data.clone();
    let server = TestServer::start(move |request, stream, _| {
        send_range(stream, &request, &served, Some(Duration::from_millis(30)));
    });
    let directory = tempfile::tempdir().unwrap();
    let url = server.url("/resume-rename.bin");
    let mut spec = spec_for(&url, &directory);
    spec.adaptive = false;
    spec.conflict = ConflictPolicy::Rename;
    spec.file_name = Some("resume-rename.bin".into());

    let mut handle = spawn_download(spec.clone(), RunOptions::default());
    let mut events = handle.subscribe();
    let control = handle.control();
    let waiter = tokio::spawn(async move { handle.wait().await });
    let paused = loop {
        match timeout(Duration::from_secs(15), events.recv())
            .await
            .expect("no progress before timeout")
            .expect("event channel closed")
        {
            DownloadEvent::Progress { progress } if progress.done >= 96 * 1024 => {
                control.pause();
                break timeout(Duration::from_secs(20), waiter)
                    .await
                    .expect("pause timed out")
                    .expect("download task panicked");
            }
            _ => continue,
        }
    };
    assert_eq!(paused.status, "paused", "wrong pause result: {:?}", paused.error);
    assert!(paused.bytes > 0);
    let target = final_path(&directory, "resume-rename.bin");
    assert!(target.with_extension("bin.part").exists());

    // This is the desktop task-manager path: the saved name is passed again
    // with the Rename policy. The task's own .part is not a competing file.
    let result = timeout(Duration::from_secs(30), spawn_download(spec, RunOptions::default()).wait())
        .await
        .expect("resume timed out");
    assert!(result.ok, "resume failed: {:?}", result.error);
    assert!(result.resumed_from_bytes > 0, "expected the existing checkpoint to be reused");
    assert_eq!(result.resumed_from_bytes, paused.bytes);
    assert_eq!(result.path.as_deref(), target.to_str());
    assert!(!final_path(&directory, "resume-rename (1).bin").exists());
    assert_eq!(fs::read(&target).unwrap(), *data);
    assert_no_intermediate_state(&target);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_without_ranges_falls_back_to_one_stream() {
    let data = Arc::new(sample_bytes(540 * 1024 + 9));
    let served = data.clone();
    let server = TestServer::start(move |request, stream, _| {
        send_full(stream, &request, &served, None);
    });
    let directory = tempfile::tempdir().unwrap();
    let mut spec = spec_for(&server.url("/plain.bin"), &directory);
    spec.adaptive = true;
    let result = timeout(Duration::from_secs(20), spawn_download(spec, RunOptions::default()).wait())
        .await
        .expect("single stream timed out");
    assert!(result.ok, "single-stream fallback failed: {:?}", result.error);
    assert_eq!(result.range_supported, Some(false));
    assert!(result.connections <= 1, "single stream reported many connections");
    let path = final_path(&directory, "plain.bin");
    assert_eq!(fs::read(&path).unwrap(), *data);
    assert_no_intermediate_state(&path);

    let body_get = server
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.method == "GET" && request.header("range").is_none())
        .count();
    assert!(body_get >= 1, "the fallback GET was not observed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_truncated_body_is_retried_and_then_completed() {
    let data = Arc::new(sample_bytes(384 * 1024 + 5));
    let served = data.clone();
    let first_truncated = Arc::new(AtomicBool::new(false));
    let flag = first_truncated.clone();
    let server = TestServer::start(move |request, stream, _| {
        let is_probe = request.header("range").is_some();
        if !is_probe && !flag.swap(true, Ordering::SeqCst) {
            let headers = common_headers(served.len() as u64, None, served.len() as u64);
            send_head(stream, "200 OK", &headers);
            let _ = stream.write_all(&served[..served.len() / 2]);
            let _ = stream.flush();
            return;
        }
        send_full(stream, &request, &served, None);
    });
    let directory = tempfile::tempdir().unwrap();
    let mut spec = spec_for(&server.url("/flaky.bin"), &directory);
    spec.no_range = true;
    spec.retries = 4;
    let result = timeout(Duration::from_secs(25), spawn_download(spec, RunOptions::default()).wait())
        .await
        .expect("retry timed out");
    assert!(result.ok, "retry did not recover: {:?}", result.error);
    assert_eq!(fs::read(final_path(&directory, "flaky.bin")).unwrap(), *data);
    assert!(first_truncated.load(Ordering::SeqCst));
    assert!(server.request_count() >= 3, "probe, truncation and retry expected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn digest_mismatch_never_publishes_the_final_file() {
    let data = Arc::new(sample_bytes(220 * 1024 + 1));
    let served = data.clone();
    let server = TestServer::start(move |request, stream, _| {
        send_range(stream, &request, &served, None);
    });
    let directory = tempfile::tempdir().unwrap();
    let mut spec = spec_for(&server.url("/wrong.bin"), &directory);
    spec.expected_sha256 = Some("0".repeat(64));
    let result = timeout(Duration::from_secs(20), spawn_download(spec, RunOptions::default()).wait())
        .await
        .expect("verification timed out");
    assert!(!result.ok);
    let error = result.error.expect("verification error details");
    assert_eq!(error.code, "verification_failed");
    assert!(!final_path(&directory, "wrong.bin").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_writer_gets_locked_while_the_first_holds_the_target() {
    let data = Arc::new(sample_bytes(1024 * 1024 + 7));
    let served = data.clone();
    let server = TestServer::start(move |request, stream, _| {
        send_range(stream, &request, &served, Some(Duration::from_millis(45)));
    });
    let directory = tempfile::tempdir().unwrap();
    let url = server.url("/busy.bin");
    let spec = spec_for(&url, &directory);
    let first = spawn_download(spec.clone(), RunOptions::default());
    let mut events = first.subscribe();
    let first_control = first.control();
    let first_waiter = tokio::spawn(async move { first.wait().await });

    loop {
        match timeout(Duration::from_secs(15), events.recv())
            .await
            .expect("no first-writer progress")
            .expect("event channel closed")
        {
            DownloadEvent::Progress { progress } if progress.done > 0 => break,
            _ => continue,
        }
    }

    let second = timeout(Duration::from_secs(20), spawn_download(spec, RunOptions::default()).wait())
        .await
        .expect("second writer timed out");
    assert!(!second.ok);
    assert_eq!(second.error.as_ref().map(|error| error.code.as_str()), Some("locked"));
    assert_eq!(second.bytes, 0);

    first_control.pause();
    let stopped = timeout(Duration::from_secs(20), first_waiter)
        .await
        .expect("pause timed out")
        .expect("first worker panicked");
    assert_eq!(stopped.status, "paused", "pause failed: {:?}", stopped.error);
    assert!(!final_path(&directory, "busy.bin").exists());
}
