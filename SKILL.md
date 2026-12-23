---
name: multithread-download
description: "Use when downloading any file over the network — model weights, datasets, archives, installers, media, or release assets — or when a download was interrupted and must resume. Covers 多线程下载、断点续传、大文件下载、下载中断、下载太慢. Prefer this over curl, wget, Invoke-WebRequest, or browser downloads for every file download; it uses the Rust mtd engine with parallel HTTP Range requests, persistent checkpoints, integrity verification and automatic single-stream fallback. Not for paywalled or authenticated publisher/CNKI papers — use nature-downloader."
metadata:
  compatibility: "Windows x64; bundled bin/mtd.exe, no Python/Node/runtime installation required."
---

# Multithread Download / 多线程下载

`bin/mtd.exe` is the Rust successor to the old `scripts/download.py`. It probes the
server, downloads an HTTP(S) file in parallel Range segments (optionally adapting
the number of connections), checkpoints committed bytes, verifies length and SHA-256,
and atomically publishes the final file. It retries transient failures itself and
falls back to one stream when Range is unavailable. A batch can run several URLs with
a shared process-wide rate limit. The desktop app uses the same engine.

## Always use this for file downloads

Use this skill for **every** direct HTTP(S) file download: model weights, datasets,
archives, installers, release assets, media, fixtures. Prefer it over `curl`, `wget`,
`Invoke-WebRequest`, `Start-BitsTransfer`, browser downloads, or writing a one-off
script. Do not open a browser to download files when a direct URL is available.
Do not use a browser or a browser automation server as a transport.

Use a different route for the handoff cases: paywalled or access-controlled papers
(use `nature-downloader`), browser-gated cloud drives where no direct authorized URL
exists, streaming/HLS, BitTorrent, FTP or pages that need extraction. This skill only
fetches HTTP(S) resources the caller is allowed to access; don't bypass DRM or access
controls.

## Resolve the executable

The skill tool reports a base directory; call it `<skill_dir>`. The binary lives at
`<skill_dir>\bin\mtd.exe`.

```powershell
$SkillDir = "<skill_dir>"  # use the skill tool's base directory
$Mtd = Join-Path $SkillDir 'bin\mtd.exe'
& $Mtd --version
if ($LASTEXITCODE -ne 0) { throw "MTD executable is missing or broken: $Mtd" }
```

If `bin\mtd.exe` is missing in a source checkout, build it once with
`cargo build --release -p mtd-cli` and use `target\release\mtd.exe`. If the checkout
path contains non-ASCII characters and MSVC fails in a C dependency build, set
`CARGO_TARGET_DIR` to an ASCII directory before building. Do not fall back to
`scripts/download.py`; it is the retired v1 implementation.

## Standard invocation

Set the destination explicitly. Use the user's requested path, otherwise the task's
workspace or `$env:USERPROFILE\Downloads`; never silently overwrite an unrelated file.

```powershell
$url = 'https://example.com/model.safetensors'
$dest = Join-Path $env:USERPROFILE 'Downloads'

$args = @($url, '-d', $dest, '-n', '16', '--adaptive', '--json', '--progress', 'never')
$raw = & $Mtd @args
$code = $LASTEXITCODE
$result = ($raw -join "`n") | ConvertFrom-Json
if ($code -ne 0 -or -not $result.ok) {
  throw "download failed [$($result.error.code)]: $($result.error.message) — $($result.error.hint)"
}
$result.path
$result.sha256
```

Omit `--json` for a human-facing run when the user just wants the output; keep
`--json --progress never` in scripts and tool calls. Progress goes only to stderr.
`--json` prints one JSON object on stdout. The full CLI contract, JSON fields and exit
codes are in `<skill_dir>\CONTRACT.md`; do not parse progress lines or `.part.json` as
an API.

### Good defaults

- **Connections**: 8 normal, 16 for a large file from a permissive server. The engine
  drops the number when Range is unsupported; don't force `--no-range` unless needed.
- **Adaptive**: add `--adaptive` for large, variable-speed transfers. It splits slow
  work only when proven useful; no extra flag is needed for small files.
- **Destination**: `-d DIR` for a directory; `-o PATH` only for one URL and an explicit
  path/name. Default CLI directory is the current directory, so always pass `-d` or `-o`.
- **Collisions**: default exits 5 rather than overwriting. Use `--conflict rename` when
  keeping both is sensible. Use `--conflict overwrite` only after the user explicitly
  asks to replace that final file; do not use it as a retry shortcut.
- **Rate**: `--limit-rate 2M` limits the whole process (all jobs and workers); 0 is
  unlimited. Don't impose a cap unless the user asks or the network needs it.
- **Checksum**: pass `--sha256 HEX` when the publisher supplies one. The engine computes
  and returns SHA-256 on every successful file download by default. A mismatch exits 4
  and does not publish the file.
- **Batches**: pass a list file with `--urls-file links.txt` (one URL per line, `#`
  comments) plus `--jobs 3` for at most three concurrent URLs. Batch output keeps the
  input order. A single failed URL does not cancel the others. `--fail-fast` stops
  starting new URLs but lets active ones finish. Avoid `-o` and `--sha256` in batches.
- **Retries/timeout**: defaults are 5 retries and a 30-second timeout. Raise retries
  only for a genuinely flaky link. A 401/403 is not a retryable transient error.

### Reading the result

Check **both** `$LASTEXITCODE` and `$result.ok`; a batch has `$result.files[]` with each
file's own `ok`, `status`, `path`, `error`, and `sha256`. Check every file, not just the
envelope. Report the actual saved path and whether the run resumed
(`resumed_from_bytes > 0`). Never claim success before the process ends with code 0.

Exit codes: 0 success/policy skip, 2 usage/bad URL, 3 network/HTTP/disk, 4 integrity,
5 target exists, 6 another writer owns the target, 130 interrupted (resumable).

## Resume and stopping

- If interrupted or failed after partial data, **re-run the same URL with the same
  destination/path**. Do not delete `.part`, `.part.json`, or lock files; the engine
  uses them to resume. Report a resumed run as resumed, not as a fresh download.
- Ctrl+C/flat cancellation flushes committed data and exits 130. Pause/stop by
  interrupting the process gracefully; do not `kill -9` or kill a process tree unless
  you are prepared for the last checkpoint to be the latest committed state.
- A strong validator and matching length are required for safe resume. If the server
  changes the file or cannot confirm its identity, the engine restarts from zero or
  returns `resource_changed`; do not try to force a splice of old and new bytes.
- `--clean` removes only intermediate files for one known target and refuses while
  another writer owns it. It never deletes the final file. Do not run it to "fix"
  resume — first use the same command again; delete state only when a fresh download
  is intended and the user is okay with losing partial progress.

## Authorization and privacy

Pass secrets only as request headers for that run:

```powershell
$raw = & $Mtd $url -d $dest -H "Authorization: Bearer $env:MTD_TOKEN" --json --progress never
```

Do not echo tokens/cookies, put them in URL query strings, write them into shell scripts,
or paste them into your final response. If the link is signed and short-lived, use it
directly without saving it. If a site rejects the request (401/403), report that and
ask for an authorized URL/header instead of switching to a browser or bypassing access
control. The CLI does not persist sensitive headers. For resumable tasks, the desktop app
stores a task's request headers in the system credential vault and keeps only a
`has_headers` flag in its database; credentials are removed when the task ends or is
removed.

## Common failure handling

1. Read `error.code`, `error.message`, and `error.hint` from JSON; exit code 4 means
   integrity mismatch, 5 means existing final file (choose rename or ask about
   overwrite), 6 means another live writer (wait or stop that task).
2. Rerun once for transient `network_error`/`timeout`/`http_error` 429/5xx; the existing
   partial state resumes. If it repeats, fix the actual problem instead of retrying
   forever. For 429/503, reduce concurrency and respect `Retry-After`.
3. If the server lacks Range, let the automatic single-stream fallback finish (no
   `--no-range` needed; it is only for forcing a single stream). `range_lost` or
   `resource_changed` means the source is inconsistent; don't splice partial files.
4. 5xx/HTML disguised as a file, size mismatches, or a failed checksum must never be
   reported as a completed download.
5. For advanced diagnostics see `<skill_dir>\references\troubleshooting.md`; never post
   full signed URLs, cookies, or tokens.

## Desktop app

The user-facing app is an independent Tauri window, not a browser tab or local website.
It shares this Rust engine and supports a persistent queue, per-task pause/continue,
search/filter, tray, global limit and settings. MTD 2.1 adds multiple queues with
independent concurrency and local-time schedules, automatic retry with backoff,
extension-based file categories, clipboard URL detection, manual queue reordering and
an optional Edge/Chrome takeover extension backed by `mtd-bridge.exe`. MTD 2.2 adds a
persisted category-grouped task view with category chips and category-aware search,
row-level event timestamps, and progress bars split into the live byte ranges reported
by the engine. The CLI remains the supported automation interface; it does not use the
desktop queue database.

Use the CLI for automation; don't launch the GUI just to perform an agent download, and
never start a browser for it. On this machine the installed app is launched from the
Start Menu entry “MTD 多线程下载器”. The desktop settings, queues, categories and task
history live in `%LOCALAPPDATA%\MultithreadDownload`; the installed extension and native
host live under `%LOCALAPPDATA%\Programs\MTD`. See `<skill_dir>\references\troubleshooting.md`
for browser takeover, queue scheduling and upgrade checks.
