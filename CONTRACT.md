# Frozen contract — `multithread-download` v1.2.0

This file is the single source of truth for the downloader CLI, artifacts, JSON output,
and expected behavior. `scripts/download.py` implements it; `tests/` and `SKILL.md` /
`references/` must describe exactly this contract. Do not invent flags or output fields.

Dev root: `D:\Progect\插件开发\多线程下载`
Installed skill target: `C:\Users\lzy\.dsh\skills\multithread-download`

## CLI

```text
python scripts/download.py URL [URL ...] [options]

  URL...                 one or more http(s) URLs; multiple URLs run as a sequential batch
      --urls-file PATH   read URLs from a file (one per line, # comments); can combine with URL...
      --fail-fast        stop a batch at the first failed URL
  -o, --output PATH      exact output path (single URL only)
  -d, --dir DIR          destination directory; filename derived (default: current directory)
      --overwrite        replace final file and discard partial state, then download fresh
      --clean            delete .part/.part.json/.part.lock for the target and exit (single URL)
      --dry-run          probe and print the plan only; writes nothing
  -n, --connections N    parallel connections, 1..32 (default 8); with --adaptive it is the cap
      --adaptive         IDM-style mode: start with half the segments, split lagging ones up to -n
      --min-chunk-size B smallest initial segment; accepts 1048576, 512K, 2MiB, 1G (default 1 MiB)
      --no-range         force single-stream mode
      --timeout SEC      socket timeout in seconds (default 30)
      --retries N        per-segment / single-stream retries (default 5)
  -H, --header 'K: V'    repeatable custom request header
      --user-agent UA    default: browser-like Chrome UA
      --limit-rate RATE  total bandwidth cap, e.g. 500K or 2M (0 = unlimited)
      --referer URL      convenience for Referer header
      --insecure         disable TLS certificate verification (explicit opt-in only)
      --sha256 HEX       expected final SHA-256 (also verifies an existing complete file)
      --no-hash          skip final SHA-256 computation (default: compute and report)
      --no-lock          skip the lock file
      --progress MODE    auto|always|never (default auto: TTY 0.5s updates, pipe 2s lines)
      --json             print one machine-readable JSON object on stdout
  -q, --quiet            suppress progress output (final summary / JSON remains)
  -v, --verbose          debug log on stderr; sensitive header values must be redacted
  -h, --help / --version
```

`-o` and `-d` are mutually exclusive. URL schemes: `http` and `https` only.
`--clean` runs without network access and does not remove the final file.
Batch rules: with more than one URL, `-o` and `--clean` are usage errors; each file is
downloaded sequentially into `-d` (or cwd), continuing after failures unless `--fail-fast`;
each file keeps its own partial state/lock and can be resumed by rerunning the same batch.

## Exit codes

| code | meaning |
|---|---|
| 0 | success: downloaded, resumed, already exists, dry-run, cleaned |
| 2 | usage/configuration error (bad flag, bad size, bad URL) |
| 3 | network / HTTP / protocol / disk-space / I/O failure |
| 4 | size or SHA-256 verification failure |
| 5 | target exists or conflict; needs `--overwrite` |
| 6 | another live process holds the download lock |
| 130 | interrupted (SIGINT/SIGTERM or Windows terminate); partial state kept |

## Artifacts (next to the final output file)

* `<out>` — final file, only created by atomic replace after verification.
* `<out>.part` — preallocated partial file (multi mode) or growing partial (single mode).
* `<out>.part.json` — state:
  ```json
  {
    "version": 1,
    "mode": "multi",
    "url": "original URL",
    "final_url": "URL after redirects",
    "path": "absolute final path",
    "total_size": 10485760,
    "etag": "\"abc\"",
    "last_modified": "Wed, 21 Oct 2026 07:28:00 GMT",
    "supports_range": true,
    "connections": 8,
    "segments": [{"start": 0, "end": 1310720, "done": 0}],
    "created_at": "ISO-8601",
    "updated_at": "ISO-8601",
    "verification_failed": false
  }
  ```
  Single-stream state: `{"version":1,"mode":"single","url":...,"final_url":...,"path":...,
  "total_size":<int|null>,"bytes":<int>,"created_at":...,"updated_at":...}`. Single-stream
  downloads are not resumable; a rerun truncates and restarts. Multi mode always uses
  segments (even with one connection) so resume works. With `--adaptive`, `segments` may
  grow during a run (late-phase rebalancing); entries remain a contiguous, non-overlapping
  partition with `done <= end - start`. The total number of persisted segments may exceed
  `-n` (up to `min(4096, max(16, 8*n))`); the number of concurrently running workers never
  exceeds the current cap. A stored split layout is resumed exactly as-is, and segments
  that do not fit under the current cap wait in the worker pool.
* `<out>.part.lock` — `{"pid": <int>, "started": "ISO-8601"}`; heartbeat is the file mtime.
* `<out>.part.json.tmp` — transient atomic state write; ignored if stale.

## JSON output (`--json`)

Success:
```json
{
  "ok": true,
  "status": "downloaded|resumed|already_exists|dry_run|cleaned",
  "url": "https://...",
  "final_url": "https://...",
  "path": "C:\\abs\\file.bin",
  "total_bytes": 10485760,
  "bytes": 10485760,
  "sha256": "hex-or-null",
  "connections": 8,
  "range_supported": true,
  "resumed_from_bytes": 0,
  "restarted": false,
  "duration_seconds": 5.2,
  "error": null
}
```
`dry_run` adds `"plan": {"filename": "...", "path": "...", "segments": 8, "total_bytes": N,
"range_supported": true}`. `cleaned` adds `"removed": ["<path>", ...]`.
`connections` is the configured parallel-connection cap; with `--adaptive` it is the
effective ramp cap before congestion backoff, so the number of actually running workers
may be lower while the download ramps up or after repeated retryable errors.

Batch mode (`--json`) prints a batch envelope instead of per-file objects:
```json
{
  "ok": true,
  "status": "batch",
  "urls": 2,
  "succeeded": 2,
  "failed": 0,
  "skipped": 0,
  "duration_seconds": 4.2,
  "files": [ { <single-URL result object> }, { <single-URL result object> } ]
}
```
Batch exit code is `0` only when every URL succeeded and none were skipped; otherwise it is
the first failed file's exit code (`130` when interrupted). `--fail-fast` stops after the
first failed file and reports the rest as `skipped`.

Error / interrupted:
```json
{
  "ok": false,
  "status": "error|interrupted",
  "url": "...",
  "final_url": null,
  "path": "C:\\abs\\file.bin-or-null",
  "total_bytes": null,
  "bytes": 0,
  "sha256": null,
  "connections": 8,
  "range_supported": null,
  "resumed_from_bytes": 0,
  "restarted": false,
  "duration_seconds": 1.2,
  "error": {"code": "probe_failed", "message": "human readable", "hint": "optional"}
}
```
Known `error.code` values: `bad_url`, `usage`, `probe_failed`, `http_error`, `tls_error`,
`timeout`, `range_lost`, `range_rejected`, `verification_failed`, `size_mismatch`,
`target_exists`, `locked`, `disk_space`, `io_error`, `unexpected`, `interrupted`.
Human-readable errors also go to stderr.

## Behavior invariants

1. **Probe** — HEAD first, falling back to `GET Range: bytes=0-0`. Range is supported only
   when a real `206` with parseable `Content-Range` is returned; a missing `Accept-Ranges`
   header must NOT disable ranges (OVH omits it but supports 206). `200` ⇒ single stream;
   unknown length/chunked ⇒ single stream. Probe bodies are closed after the first byte.
   Follow at most 10 redirects; record final URL. Retry 429/5xx probe responses up to 3
   attempts with backoff and `Retry-After`.
2. **Plan** — `connections = min(n, max(1, total // min_chunk_size))`; half-open segments;
   `min_chunk_size` clamps concurrency. Check free disk space when total is known.
   Filename: `Content-Disposition` (RFC 5987 and quoted forms), else final-URL basename,
   else `download`. Use basename only (no directories/traversal), replace Windows-invalid
   characters, protect reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1-9`, `LPT1-9`),
   strip trailing dots/spaces, cap at 150 chars. Create destination directories only when
   a real download starts (`--dry-run` writes nothing).
3. **Resume** — `.part` + valid state with matching total and strong ETag (or Last-Modified
   when no ETag is available) ⇒ resume each segment at `start + done` with `If-Range`.
   Validate `206` and `Content-Range` start; loop when a server returns a shorter 206 body.
   On identity change or loss of range support, discard partial artifacts and restart with
   `restarted: true`. If a server answers `200` mid-transfer, abort with `range_lost`
   (state preserved); a later run restarts single-stream. Never silently delete a partial
   file except for `--overwrite`, `--clean`, or an identity change.
4. **Transfer** — preallocate `.part` in multi mode; each worker uses its own unbuffered
   file handle and writes at absolute offsets. Advance `done` only after the OS write
   returns, so killed processes cannot claim bytes that were never written. Retry network
   errors, 408, 429, and 5xx with exponential backoff + jitter and `Retry-After`; do not
   retry 401/403/404/410. Progress goes to stderr (ASCII only) and state is checkpointed
   atomically about twice a second; the reporter keeps the lock mtime fresh.
5. **Finalize** — verify total size; compute SHA-256 unless `--no-hash`; on mismatch set
   `verification_failed`, keep `.part`/state, exit 4, do not touch the final path. Then
   fsync and `os.replace(part, final)`, delete state/lock, emit summary/JSON.
   Existing final file: matching size (or matching `--sha256`) ⇒ `already_exists`, exit 0;
   otherwise exit 5 unless `--overwrite`.
6. **Lock** — created with `O_EXCL`. A lock whose PID is dead is reclaimed automatically
   (critical for kill-and-resume). A live PID ⇒ exit 6. `--no-lock` skips this.
7. **Signals** — SIGINT/SIGTERM set a stop event, checkpoint state, exit 130, keep artifacts.
8. **Security/encoding** — http(s) only; TLS verification on by default. Strip
   `Authorization`, `Cookie`, `Proxy-Authorization` whenever the redirect changes origin
   (scheme, host, or port); warn on HTTPS→HTTP downgrade. Never print secret header values.
   Force UTF-8 stdout/stderr (`errors="replace"`), ASCII progress UI; JSON may contain
   non-ASCII paths. Single download per output path at a time.
9. **Existing complete file** — if `--sha256` is supplied, hash it; mismatch ⇒ exit 4 with
   a hint to use `--overwrite`. Without a hash, matching size is accepted with a warning.
10. **`--clean`** — removes `<out>.part`, `.part.json`, `.part.json.tmp`; removes `.lock`
    only when its PID is not alive (live lock ⇒ exit 6). Prints removed paths; `--json`
    status `cleaned`. No network access.
11. **Adaptive splitting (`--adaptive`)** — `-n` is the maximum number of concurrently
    running workers. A fresh download starts with `max(1, n // 2)` segments; segments that
    do not fit under the current cap wait in a pool. The monitor measures per-segment
    throughput from 0.2 s snapshots and asks the **slowest active** segment (fallback:
    largest remaining range) to split at its next block boundary; when the estimated
    remaining transfer time is below 3 s it asks several segments to split at once (fast
    ramp). At a split the owning worker halves its remaining range at its current position:
    it keeps the first half and the second half goes to a new worker. Splitting is allowed
    whenever the active count is below the cap, so a freed slot can split a lagging segment
    later in the transfer (late-phase rebalancing); total persisted segments may therefore
    exceed `-n`, bounded by `min(4096, max(16, 8*n))`. A split needs at least
    `2 * 512 KiB` remaining, and bytes are never duplicated or missed. Adaptive mode is
    ignored for `--no-range`/single-stream. `--dry-run` reports the initial segment count
    while `connections` reports the effective cap.
12. **Congestion backoff (`--adaptive` only)** — retryable failures (network errors, 408,
    429, 5xx) are reported to the manager. Three such events within 10 s lower the current
    worker cap by one (minimum 1), pause splits for 15 s, and emit an informational log;
    the reduction lasts for the run and prevents making a per-IP/concurrency limit worse.
    Running workers finish normally; no data is discarded and resume is unaffected.
13. **Bandwidth limit (`--limit-rate`)** — one process-wide token bucket shared by all
    segment and single-stream workers, and across sequential batch files. `0` (default) is
    unlimited. Burst is up to 1 s of the configured rate (capped at 1 MiB); the long-run
    average equals the configured rate. Throttle waits are interruptible.
14. **Batch queue** — multiple positional URLs and/or `--urls-file` run sequentially in
    input order. Each URL keeps its own target path, lock, probe, state and resume
    semantics; failures are reported per file and the queue continues unless `--fail-fast`.
    One signal handler and one `--limit-rate` bucket apply to the whole batch. `--json`
    emits the batch envelope described above; the human summary prints one line per file
    plus totals. `-o`, `--clean`, and multiple URLs are mutually exclusive as documented.

## Test-server requirements (owner: test-harness)

Use `http.server.ThreadingHTTPServer` on `127.0.0.1:0`, `protocol_version = "HTTP/1.1"`,
deterministic content generation, HEAD + Range support, and a thread-safe request log.
Suggested endpoints (names may differ; behavior must be covered):

* `/file/<size>` — 206 ranges, stable ETag/Last-Modified, optional RFC 5987
  `Content-Disposition`.
* `/norange/<size>` — ignores Range, always 200 with full length.
* `/chunked/<size>` — 200, `Transfer-Encoding: chunked`, no Content-Length.
* `/redirect?to=...` — 302.
* `/etag/<size>` — ETag driven by a test-controlled server generation/flip (call a control
  method or `/__control` endpoint between runs). Do NOT change the ETag on every request
  during a transfer: that makes `If-Range` fail mid-download and tests the wrong thing.
* `/rate/<size>?bps=N` — throttled range server for kill/resume.
* `/drop/<size>?at=N` — closes the connection after N bytes once; the test arms it after
  the probe (control flip) or accepts a probe-safe threshold, then expects retry success.
* `/rangelost/<size>` — range requests OK until the test flips the server (via control
  endpoint/method); afterwards it returns a 200 full body so the downloader aborts.
* `/flaky429/<size>?fails=2` — 429 + `Retry-After: 0` for the first N requests; account for
  the probe's HEAD/GET requests (probe retries 429 up to 3 attempts) and/or arm after probe.
* `/disposition/<size>` — `filename*=UTF-8''...` attachment name.
* `/auth/<size>` — requires `X-Test-Token`; 401 otherwise.
* `/status/<code>` — error status endpoint (404, etc.).

Tests: stdlib `unittest`, spawn the downloader with `sys.executable`, `--progress never
--quiet --json` where determinism matters, `encoding="utf-8"`, unique temp dirs, and skip
real-network tests by default. Cover every numbered invariant above plus:
`-n 1`/`--no-range`/clamped connections; small file; redirect; cross-host redirect strips
Authorization; 404; 429 retry; dropped connection retry; kill at ≥25% then immediate
resume (Windows `terminate()` ⇒ dead-PID lock reclamation); ETag change ⇒ restart;
range-lost; wrong `--sha256`; already-exists and `--overwrite`; `--clean`; `--dry-run`
creates nothing; Content-Disposition/UTF-8 filename; filename sanitizer unit tests; lock
live/dead; cp936 (`PYTHONIOENCODING=cp936`) does not crash JSON output; JSON schema;
`python -S --help`; header redaction; auth header success.
**Adaptive:** with a throttled Range server and `-n 8 --adaptive`, verify the download
succeeds with the correct hash, the `.part.json` segment list grows beyond the initial
`n // 2` count and may exceed `n` through late-phase rebalancing (bounded by
`min(4096, max(16, 8*n))`), every snapshot is a contiguous partition, and concurrently
running workers never exceed `n` (track concurrency in the test server). Kill during a
split layout and rerun with a smaller `-n`; it must resume the stored layout to the correct
hash. On a fast endpoint, verify the burst ramp reaches the cap quickly. With an endpoint
or controller that makes one range much slower, verify rate-based targeting splits the slow
segment and late rebalancing creates work after fast segments finish. Verify `--adaptive
-n 1` stays one segment and no-Range/chunked stays single-stream. Assert `--dry-run --json`
reports `plan.segments == max(1, n // 2)` and `connections == n`. Arm repeated retryable
429/5xx errors and assert an informational `congestion` log (cap reduced) while the final
hash is still correct.
**Limit rate:** download a 2 MiB local file with `--limit-rate 512K`; elapsed time must be
at least ~2.5 s (burst allowance) and the hash must be correct; a batch shares one bucket.
**Batch:** two URLs produce a batch JSON envelope and exit 0; one 404 plus one good URL
continues after the failure and exits with the failure code; `--fail-fast` leaves the rest
`skipped`; `--urls-file` (with comments) works; batch `--dry-run` creates nothing; `-o` or
`--clean` with multiple URLs is a usage error; per-file partial state can be resumed by
rerunning the batch.

## Documentation requirements (owner: skill-docs)

`SKILL.md` frontmatter exactly:

```yaml
---
name: multithread-download
description: "Use when downloading any file over the network — model weights, datasets, archives, installers, media, or release assets — or when a download was interrupted and must resume. Covers 多线程下载、断点续传、大文件下载、下载中断、下载太慢. Prefer this over curl, wget, Invoke-WebRequest, or browser downloads for every file download; it uses parallel HTTP Range requests with persistent per-segment state and automatic single-stream fallback. Not for paywalled or authenticated publisher/CNKI papers — use nature-downloader."
metadata:
  compatibility: Requires Python 3.8+ on PATH (stdlib only); no third-party packages.
---
```

Body must cover: always-use-this policy (resolve `<skill_dir>` from the skill tool base
directory), quick start with PowerShell quoting (single URL, batch URLs, `--urls-file`),
workflow (choose destination → optional `--dry-run` → run `--json` → verify → report),
resume rules (rerun same command, never delete `.part*`, use `--clean` to reset), **adaptive
`--adaptive` mode** (IDM-style: starts at half the effective `-n` cap, splits the slowest
active segment by measured throughput up to the cap, fast burst ramp when the transfer is
short, late-phase rebalancing may persist more segments than the active cap, `-n` is the
active cap, congestion backoff lowers it on repeated retryable errors, needs Range and
state stays resumable), **total bandwidth limit `--limit-rate`** (process-wide bucket,
applies across a batch), **batch queue** (multiple URLs and/or `--urls-file`, sequential,
continue-on-error, `--fail-fast`, batch JSON envelope and exit-code rule, one URL per `-o`
/`--clean`), common-options table, exit-code table, handoff
rules (nature-downloader for papers/CNKI/auth; browser for JS-gated Drive/OneDrive; HLS/FTP/
torrent unsupported), Windows/PowerShell notes, reporting format, legal/authorized-use note,
and bilingual examples. Keep it under ~500 lines; point to `references/troubleshooting.md`
for deeper diagnosis. `references/troubleshooting.md`: state-file anatomy (including
adaptive split/rebalanced segments), recovery recipes,
lock recovery, HTTP 401/403/404/416/429/5xx, TLS/proxy/DNS, hash/size mismatch, disk,
long paths, limitations (including no built-in browser takeover). `README.md`: why stdlib,
test commands, E2E command, exact install command, reinstall flow, version 1.2.0 design
notes (rate-based scheduling, rebalancing, fast ramp, congestion backoff, limiter, batch).

## Ownership / write scopes

* Lead — `scripts/download.py`, `CONTRACT.md`, install, integration fixes.
* test-harness — `tests/` only.
* skill-docs — `SKILL.md`, `references/`, `README.md` only.
* verifier — no project writes; use `%TEMP%`.

Never edit another owner's files. Report failures to the Lead instead of patching them.
