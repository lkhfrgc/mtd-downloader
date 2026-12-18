---
name: multithread-download
description: "Use when downloading any file over the network — model weights, datasets, archives, installers, media, or release assets — or when a download was interrupted and must resume. Covers 多线程下载、断点续传、大文件下载、下载中断、下载太慢. Prefer this over curl, wget, Invoke-WebRequest, or browser downloads for every file download; it uses parallel HTTP Range requests with persistent per-segment state and automatic single-stream fallback. Not for paywalled or authenticated publisher/CNKI papers — use nature-downloader."
metadata:
  compatibility: Requires Python 3.8+ on PATH (stdlib only); no third-party packages.
---

# Multithread Download / 多线程下载

`scripts/download.py` is a stdlib-only Python downloader for `http`/`https` URLs. It
probes the server, splits each file into parallel HTTP Range segments (optionally ramping
the connection count IDM-style with `--adaptive`), checkpoints per-segment state to disk,
verifies size and SHA-256, and atomically moves each finished file into place. Several URLs
can be queued as a sequential batch, `--limit-rate` caps total bandwidth, and interrupted
downloads resume by rerunning the same command; servers without Range support
automatically fall back to a single stream.

## Always use this for file downloads (policy)

Use this skill for **every** file download over HTTP(S): model weights, datasets,
archives, installers, release assets, media files, fixtures. Prefer it over `curl`,
`wget`, `Invoke-WebRequest`, `Start-BitsTransfer`, or clicking a browser download.

It exists because a plain download has no resume, no integrity check, and no honest
reporting. This one does, and it retries transient network failures for you. Do not
improvise a one-off downloader when this skill is available.

Only skip it for the handoff cases at the end of this document (papers under
access control, browser-gated cloud drives, streaming/torrent protocols).

## Resolve the skill directory

The skill tool reports a **base directory** for this skill; call it `<skill_dir>`.
In commands below, `<skill_dir>` is that directory — on this machine the installed
skill normally lives at `C:\Users\lzy\.dsh\skills\multithread-download`.

Set one variable per shell session and reuse it:

```powershell
$SkillDir = "C:\Users\lzy\.dsh\skills\multithread-download"  # use the base directory the skill tool reported
$DL = Join-Path $SkillDir "scripts\download.py"
python --version   # must be Python 3.8 or newer
python -S $DL --help   # smoke check: stdlib only, works without site-packages
```

`references/troubleshooting.md` lives next to this file; open
`Join-Path $SkillDir "references\troubleshooting.md"` when a download misbehaves in a
way this document does not explain.

## Quick start

```powershell
# Download into a chosen directory; the filename is derived from the server
# (Content-Disposition, else final-URL basename, sanitized for Windows).
python $DL "https://example.com/assets/model.bin" -d "D:\Downloads"

# Exact output path, more connections, expected checksum supplied up front.
python $DL "https://example.com/model.bin" -o "D:\Downloads\model.bin" -n 16 --sha256 "3f9a...hex..."

# Inspect the plan without writing or downloading anything.
python $DL "https://example.com/big.iso" -d "D:\Downloads" --dry-run --json

# Sequential batch: more than one URL runs the queue and keeps going after failures.
python $DL "https://example.com/a.bin" "https://example.com/b.bin" -d "D:\Downloads" --json

# Queue URLs from a file (one per line, # comments ignored), optionally capped bandwidth.
python $DL --urls-file "D:\lists\downloads.txt" -d "D:\Downloads" --limit-rate 2M --json
```

### PowerShell quoting rules

* Always wrap URLs in quotes. `&` is a PowerShell operator and unquoted URLs containing
  `?a=1&b=2` will break the command. Use double quotes normally; use single quotes when
  the URL contains `$` (for example signed query strings).
* Quote every path that contains spaces, Chinese characters, or brackets.
* Headers: `-H "Authorization: Bearer $token"`. Keep secrets in variables, not in the
  command log. `-v` redacts known secret header values, but do not rely on that alone.
* A URL is a literal argument — do not pass it through `Invoke-Expression` or string
  concatenation without quoting.

## Workflow — do all five steps

1. **Choose the destination.** Always pass `-d DIR` or `-o PATH` explicitly (for a batch,
   use `-d`); never let a download land in whatever the current directory happens to be.
   `-d` takes a directory and derives filenames; `-o` takes the exact output file path (or
   an existing directory) for a single URL. They are mutually exclusive. Parent directories
   are created only when a real download starts. Decide now and keep the same target for
   any resume.
2. **Optionally dry-run.** `--dry-run --json` probes the server and prints the plan
   (`filename`, `path`, `segments`, `total_bytes`, `range_supported`) but downloads
   nothing, writes nothing, and creates no directories. Use it to confirm the resolved
   filename, size, and Range support before a large download (it does not reserve or check
   disk space — compare `plan.total_bytes` with free space yourself).
3. **Run with `--json`.** Capture the JSON object printed on stdout — a single-file result,
   or a batch envelope when several URLs were queued. Progress is written to stderr (ASCII
   only), so stdout stays parseable; add `--quiet` or `--progress never` in scripts. Wait
   for the process to exit and read its exit code.
4. **Verify.** Require exit code `0` and `ok: true`. For one file, check `bytes` equals
   `total_bytes` when the total is known, and compare `sha256` with a published checksum
   when one exists. If you know the expected SHA-256, pass `--sha256 HEX` **up front**: a
   mismatch then exits `4` instead of leaving a corrupt final file. Hashing is on by
   default (`--no-hash` skips it). For a batch, check the envelope counters and every
   `files[]` entry as you would a single result.
5. **Report** path, size, SHA-256, elapsed time, average speed, and the status — including
   `resumed_from_bytes` when the download resumed. For a batch, report one line per
   `files[]` entry plus totals. See the report template below.

### JSON fields you may rely on

Single-file result: `ok`, `status` (`downloaded` | `resumed` | `already_exists` |
`dry_run` | `cleaned`), `url`, `final_url`, `path`, `total_bytes`, `bytes`, `sha256` (hex
or `null`), `connections`, `range_supported`, `resumed_from_bytes`, `restarted`,
`duration_seconds`, `error` (`null` on success, otherwise `{code, message, hint}`).
`dry_run` adds `plan`; `cleaned` adds `removed`. On failure `ok` is `false`, `status` is
`error` (or `interrupted` for exit `130`), and `error` is an object with `code`, `message`,
and optional `hint`.

`connections` is the **effective parallel-connection cap**, not the number of currently
running workers: it can be clamped down by file size or `--min-chunk-size`, and with
`--adaptive` congestion backoff may lower it further during the run. It can differ from
`len(segments)` after late-phase rebalancing (more persisted segments than the cap).

With several URLs, `--json` prints a **batch envelope** instead:
`ok`, `status: "batch"`, `urls`, `succeeded`, `failed`, `skipped`, `duration_seconds`,
`files` (each entry is a normal single-file result). A single queued URL keeps the
single-file object.

### Report template

```text
Downloaded: D:\Downloads\model.bin
Size:       12,345,678 bytes (11.8 MiB)
SHA-256:    3f9a...c41d  (verified / not supplied)
Status:     downloaded | resumed from 4.2 MiB | already_exists
Speed:      5.2 MB/s  (duration 2.4 s, 8 connections)

Batch: 2 succeeded, 1 failed, 0 skipped
1. downloaded  https://example.com/a.bin -> D:\Downloads\a.bin (12.3 MB, sha256=...)
2. failed      https://example.com/b.bin (http_error: HTTP 404)
3. downloaded  https://example.com/c.bin -> D:\Downloads\c.bin (5.1 MB, sha256=...)
```

Report the absolute `path` from the JSON, not the URL and not a guessed filename.

## Interruption and resume rules

* **Rerun the identical command.** Same URL, same `-o`/`-d` target. The downloader reads
  `<out>.part` and `<out>.part.json`, resumes each segment where it stopped, and reports
  `status: "resumed"` with `resumed_from_bytes > 0`. A rerun after an interruption — exit
  `130` for a handled Ctrl+C/SIGTERM, or a forcibly killed process — or after exit `3`
  (gave up after retries) resumes; it does not start from zero.
* **Batch runs resume per file.** Rerun the same batch command; every URL keeps its own
  `.part*`, state, and lock, so interrupted files resume, completed files report
  `already_exists`, and `--fail-fast` only changes how far a failed queue advances.
* **Never delete `.part` or `.part.json`.** They are the resume state; deleting them
  means re-downloading from byte 0. Leave `.part.lock` alone too — it is the single-writer
  lock, released on clean exits and reclaimed automatically when its PID is dead. Never
  rename or move the target path between attempts either — that orphans the partial state.
* **To reset deliberately, use `--clean`.** It deletes the partial artifacts for the
  target and exits without network access; the finished file is not removed. Then rerun
  the normal command. `--clean` resolves the target offline from the URL plus `-o`/`-d`
  (the server-derived filename is unknown without a probe), so if the file was named from
  `Content-Disposition`, pass the exact `-o` path or check the JSON `removed` list.
  `--overwrite` is for replacing an existing *final* file: it discards partial state and
  downloads fresh, and is also the recovery path after a hash/size verification failure.
* **Exit `6` means another live process holds the lock** for this target. Wait for it or
  stop it; do not delete the lock by hand. A lock whose process is dead is reclaimed
  automatically on the next run, which is why kill-and-resume works.
* **Single-stream downloads are not resumable.** When the server does not support Range
  (or the length is unknown/chunked), the downloader falls back to one growing stream; a
  rerun truncates and restarts. Multi mode always stores segments — even with `-n 1` — so
  resume works there.
* **Server content changed** (ETag/Last-Modified/total size no longer match the state):
  the partial artifacts are discarded automatically and the download restarts with
  `restarted: true`. This is expected; just let it finish.
* **Adaptive split layouts resume as stored.** A `--adaptive` run persists every split as
  an ordinary contiguous segment; a rerun reuses that stored layout exactly — even with a
  smaller later `-n` — and stored segments beyond the current cap wait their turn.
* **Do not change options mid-download** unless you intentionally accept a fresh start.
  The command you resume with should be the command you started with.

## Common options

| Option | Meaning | Notes |
|---|---|---|
| `--urls-file PATH` | Read URLs from a file (one per line, `#` comments) | Combines with positional URLs; one queued URL keeps single-file behavior. |
| `--fail-fast` | Stop a batch at the first failed URL | Remaining URLs are reported as `skipped`. |
| `-o, --output PATH` | Exact output path | Single URL only. File, or an existing directory. Exclusive with `-d`. |
| `-d, --dir DIR` | Destination directory; filename derived | Default: current directory. Use this for batch downloads. |
| `--overwrite` | Replace the final file and discard partial state, then download fresh | Resolves exit `5`. |
| `--clean` | Delete `.part` / `.part.json` / `.part.lock` for the target and exit | Single URL only. Offline; never removes the final file. |
| `--dry-run` | Probe and print the plan only | Writes nothing, creates no directories. |
| `-n, --connections N` | Active parallel connections, `1..32` | Default `8`; with `--adaptive` this is the active-concurrency cap, not the starting count. |
| `--adaptive` | IDM-style adaptive scheduler | Starts at half the `-n` cap; splits the slowest active segment (fallback: largest remaining) at a block boundary; fast-ramps near the end; may persist more segments than the cap while active workers stay ≤ `n`. Needs server Range support. |
| `--min-chunk-size B` | Smallest initial segment | `1048576`, `512K`, `2MiB`, `1G`; default 1 MiB; clamps the planned connection cap. |
| `--no-range` | Force single-stream mode | For servers that mishandle parallel Range. |
| `--timeout SEC` | Socket timeout | Default `30`. |
| `--retries N` | Per-segment / single-stream retries | Default `5`. |
| `-H, --header 'K: V'` | Custom request header (repeatable) | For authorized direct links, cookies/tokens you supply. Header values must be Latin-1. |
| `--user-agent UA` | User-Agent override | Default: browser-like Chrome UA. |
| `--limit-rate RATE` | Total bandwidth cap, e.g. `500K`, `2M`, `0` = unlimited | One process-wide token bucket shared by all workers and by batch files; burst up to 1 s of the rate (capped at 1 MiB). |
| `--referer URL` | Convenience for a `Referer` header | Some CDNs require it. |
| `--insecure` | Disable TLS certificate verification | Explicit opt-in only; prefer fixing TLS/proxy. |
| `--sha256 HEX` | Expected final SHA-256 | 64 hex characters; also verifies an existing complete file. |
| `--no-hash` | Skip final SHA-256 computation | Default is compute and report. |
| `--no-lock` | Skip the lock file | Only for targets you know are exclusive. |
| `--progress MODE` | `auto` \| `always` \| `never` | Default `auto`: TTY 0.5 s updates, pipe 2 s lines. |
| `--json` | Print one machine-readable JSON object on stdout | Single-file result, or a batch envelope; progress still goes to stderr. |
| `-q, --quiet` | Suppress progress output | Final summary / JSON remains (suppresses the adaptive congestion info line too). |
| `-v, --verbose` | Debug log on stderr | Secret header values are redacted. |
| `-h, --help`, `--version` | Usage/version | Run these if a flag is in doubt. |

Combinations worth remembering: `-d DIR -n 16 --sha256 <hex> --json` for a verified
large download; `-d DIR --dry-run --json` to inspect; `-d DIR --clean` to reset one target;
`--urls-file LIST -d DIR --fail-fast --json` for a queue.

## Adaptive mode (IDM-like)

`--adaptive` is for large files on servers that tolerate many parallel Range requests.
`-n` is the **active-concurrency cap**: no more than `n` workers ever run at once, while
the number of persisted segments may grow beyond it.

* A fresh download starts with `max(1, n // 2)` segments (after the file-size /
  `--min-chunk-size` clamp) and ramps up. `-n 16 --adaptive` starts 8 workers and ramps
  toward the 16-connection cap; plain `-n 16` starts all 16 immediately.
* The monitor samples per-segment throughput (about every 0.2 s) and asks the **slowest
  active segment** to split (fallback: the segment with the largest remaining range). At
  its next block boundary that worker keeps the first half of its remaining range and a new
  worker takes the second half.
* When the estimated remaining transfer time drops below 3 s, it asks several segments to
  split at once (fast ramp). A split needs at least `2 × 512 KiB = 1 MiB` remaining, so no
  tiny segments are created; `-n 1 --adaptive` stays a single segment.
* **Late-phase rebalancing:** whenever a worker finishes, its slot can split a lagging
  segment or start a stored one. Persisted segments can therefore exceed `-n` (bounded by
  `min(4096, max(16, 8 × n))`) even though concurrently running workers never exceed the
  cap. A resumed layout keeps all stored segments; any beyond the current cap wait their
  turn.
* **Congestion backoff:** three retryable failures (network errors, 408, 429, 5xx) within
  10 s lower the active cap by one (minimum 1), pause new splits for 15 s, and print an
  informational `congestion detected; lowering adaptive connection cap to N` line on
  stderr. The reduction lasts for the run; running workers finish normally and no data is
  discarded. Repeated congestion means the host is limiting you: rerun with a lower `-n`.
* It requires server Range support. With `--no-range`, a non-Range/chunked server, or an
  unknown total length, adaptive mode is ignored and the transfer is single-stream.
* The segment list is always a contiguous, non-overlapping partition checkpointed as usual,
  so an interrupted adaptive download resumes from the stored layout.

`--dry-run --json` reports the **initial** segment count in `plan.segments` and the
**effective cap** in `connections`:

```powershell
# Inspect the plan before downloading: plan.segments=8 (initial), connections=16 (cap)
python $DL "https://example.com/big.iso" -d "D:\Downloads" -n 16 --adaptive --dry-run --json

# Same cap without ramp-up: starts all 16 segments immediately
python $DL "https://example.com/big.iso" -d "D:\Downloads" -n 16 --json

# IDM-style download: ramp from 8 toward the 16-connection cap
python $DL "https://example.com/big.iso" -d "D:\Downloads" -n 16 --adaptive --json
```

Use `--adaptive` when the sustainable connection count is unknown (fast links, shared
hosts, CDNs); use plain `-n` when the server is known to handle that many connections.

## Bandwidth limit (`--limit-rate`)

`--limit-rate RATE` caps the **total** download bandwidth of the process, not per
connection: `500K`, `2M`, or plain bytes; `0` means unlimited. One token bucket is shared by
all segment/single-stream workers — and by every file of a batch run. A burst of up to
about one second of the configured rate (capped at 1 MiB) is allowed, so very short
transfers can finish a little early; the long-run average settles at the configured rate.
Throttle waits are interruptible, so Ctrl+C still checkpoints and a rerun resumes.

```powershell
# Cap the whole download (all connections together) at 500 KiB/s
python $DL "https://example.com/big.iso" -d "D:\Downloads" --limit-rate 500K --json

# One shared cap for a whole batch
python $DL "https://example.com/a.bin" "https://example.com/b.bin" -d "D:\Downloads" --limit-rate 2M --json
```

## Batch downloads

Pass several URLs and/or a URL list to run a sequential batch:

```powershell
# Sequential batch; one failing URL does not stop the rest.
python $DL "https://example.com/a.bin" "https://example.com/b.bin" -d "D:\Downloads" --json

# Queue from a file: one URL per line, blank lines and # comments ignored.
python $DL --urls-file "D:\lists\downloads.txt" -d "D:\Downloads" --json

# Positional URLs combine with --urls-file; --fail-fast stops after the first failure.
python $DL --urls-file "D:\lists\downloads.txt" "https://example.com/c.bin" -d "D:\Downloads" --fail-fast --json
```

* URLs run **sequentially** in input order (positional URLs first, then the file). Each
  file keeps its own target, probe, `.part`/state/lock, retries, and resume behavior.
* A failed file is reported and the queue continues unless `--fail-fast` is set; with
  `--fail-fast`, remaining URLs are reported as `skipped`.
* Use `-d` for batches: `-o` and `--clean` are usage errors (exit `2`) when more than one
  URL is queued. A single URL — positional or from `--urls-file` — keeps normal
  single-file behavior, including `-o`/`--clean` and the single-file JSON object.
* `--json` prints one **batch envelope**:
  `ok`, `status: "batch"`, `urls`, `succeeded`, `failed`, `skipped`,
  `duration_seconds`, and `files` (one normal single-file result per URL).
  The exit code is `0` only when every URL succeeded and none were skipped; otherwise it is
  the first failing file's exit code (an interrupted batch exits `130` unless an earlier
  file already failed). Batch `--dry-run` probes
  every URL, reports `dry_run` entries in the envelope, and writes nothing.
* Rerunning the same batch resumes interrupted files per file; completed ones report
  `already_exists`. One `--limit-rate` bucket and one signal handler cover the whole batch.

## Exit codes

| Code | Meaning | What to do |
|---|---|---|
| `0` | Success: downloaded, resumed, already exists, dry-run, or cleaned | Read `status` in the JSON; report it. |
| `2` | Usage/configuration error (bad flag, bad size, bad URL) | Fix the command; do not retry blindly. `--help` is authoritative. |
| `3` | Network / HTTP / protocol / disk-space / I/O failure | Retry the same command once; if it repeats, read `error.code` and troubleshooting. |
| `4` | Size or SHA-256 verification failure | Do not use the file. Partial state is kept; re-check the expected hash, then rerun with `--overwrite` (or `--clean` first). |
| `5` | Target exists or conflict; needs `--overwrite` | Verify the existing file if it is complete, otherwise rerun with `--overwrite`. |
| `6` | Another live process holds the download lock | Wait for it to finish, or stop that process; dead-PID locks are reclaimed automatically. |
| `130` | Interrupted (Ctrl+C or SIGTERM handled by the downloader) | Partial state is kept. Rerun the identical command to resume. A forcibly killed process keeps the same artifacts, so the rerun resumes too. |

For a batch, each file follows the same codes, but the process exit code is the **batch
result**: `0` only when every URL succeeded and none were skipped; otherwise the first
failing file's exit code (an interrupted batch exits `130` unless an earlier file already
failed). Inspect `failed`, `skipped`, and each `files[]` entry to find the cause; the first
failure does not stop the queue unless `--fail-fast` is set.

Exit code and JSON agree for failures raised after argument parsing: `ok` is `false`,
`status` is `error` (or `interrupted` for `130`), and `error.code` is one of `bad_url`,
`usage`, `probe_failed`, `http_error`, `tls_error`, `timeout`, `range_lost`,
`range_rejected`, `verification_failed`, `size_mismatch`, `target_exists`, `locked`,
`disk_space`, `io_error`, `unexpected`, `interrupted`. Argument-parsing errors are the
exception: the process exits `2` and writes usage text to stderr without a JSON object,
even when `--json` was requested. (`usage` errors validated after parsing — for example an
out-of-range `--connections` — still produce a JSON error object.)

## Handoff rules — when not to use this skill

* **Paywalled, authenticated, or institutional papers** (publisher PDFs, CNKI, library
  access): use the `nature-downloader` skill. Never try to bypass a paywall, login, or
  DRM with this downloader, and never ask the user to paste session cookies for that.
* **JS-gated Google Drive / OneDrive / Dropbox share pages:** the page is HTML, not the
  file. Use a browser download or the cloud provider's official sync client. If the user
  can produce a direct authorized `http(s)` file URL, then use this skill on that URL.
* **Streaming protocols** — HLS (`.m3u8`), DASH (`.mpd`), FTP/SFTP, torrent/magnet — are
  unsupported; only `http` and `https` file URLs work. Recommend `ffmpeg`, the provider's
  client, or a torrent client instead.
* **Anti-bot / JS challenge pages** (Cloudflare interstitials, "verify you are human"):
  the downloader cannot execute JavaScript. Ask the user for a direct link or use an
  authorized browser flow.
* **Cookie/session-protected files with a direct URL:** if the user can legally supply
  headers, pass them with `-H` (and `--referer`); otherwise hand off as above.

## Windows / PowerShell notes

* Quote paths containing spaces, Chinese characters, or parentheses; for example
  `-d "D:\我的下载\模型"`. PowerShell 5.1 and 7 both work.
* Quote URLs containing `&`; use single quotes if the URL contains `$`.
* `--urls-file` accepts UTF-8 (a BOM is tolerated), one URL per line; blank lines and lines
  starting with `#` are ignored. Quote the path if it contains spaces or Chinese characters.
* `python` must be 3.8+ and on `PATH`. The script is stdlib-only — if `python -S $DL
  --help` works, the environment is fine.
* The script forces UTF-8 output even on a cp936 console, and JSON may contain
  non-ASCII paths. If your terminal still mangles Chinese output, set
  `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8` before capturing, and parse
  JSON with `ConvertFrom-Json` rather than regular expressions.
* Long paths: keep the destination root short (for example `D:\dl`). The derived
  filename is capped at 150 characters, but total paths above the 260-character legacy
  limit can still fail unless Windows long-path support is enabled. Prefer a short
  destination over renaming files afterwards.
* Invalid characters and Windows reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1-9`,
  `LPT1-9`) in server-provided filenames are sanitized automatically. To control the name
  exactly, pass `-o`.
* Antivirus/indexing may briefly hold a freshly written `.part` file; a transient
  `io_error` usually clears on one retry.
* Cross-check the final file independently:
  `Get-FileHash "D:\Downloads\model.bin" -Algorithm SHA256`.
* Automating: `$LASTEXITCODE` holds the exit code; progress is on stderr, JSON on stdout.

```powershell
$json = python $DL "https://example.com/model.bin" -d "D:\Downloads" --json --quiet
$code = $LASTEXITCODE
if ($code -eq 0) {
    $r = $json | ConvertFrom-Json
    "OK $($r.status): $($r.path) ($($r.total_bytes) bytes, sha256=$($r.sha256))"
} else {
    $r = $json | ConvertFrom-Json
    "FAIL exit=$code code=$($r.error.code): $($r.error.message)"
}
```

## Bilingual example prompts

Chinese:

* “帮我把 `https://example.com/data.tar.gz` 下载到 `D:\Downloads`，用 16 个线程。”
* “这个模型权重下载到 60% 断了，继续下载。” → rerun the identical command.
* “先看看 `https://example.com/big.iso` 能不能断点续传，别浪费磁盘。” → `--dry-run --json`.
* “下载后帮我核对 SHA-256：`3f9a...`。” → `--sha256`.
* “这个 Google Drive 分享链接下载一下。” → hand off to browser / official client.
* “把 `D:\lists\downloads.txt` 里的链接依次下载到 `D:\Downloads`，坏一个继续下一个。” → batch with `--urls-file`.
* “下载太占带宽了，限速 2 MB/s，三个链接排队下。” → `--limit-rate 2M` + multiple URLs.
* “多线程下载被服务器限速/报 429 了。” → rerun with a lower `-n`; `--adaptive` backs off automatically.

English:

* "Download `https://example.com/archive.zip` to `D:\Downloads` with 8 connections."
* "The download dropped; resume it without starting over."
* "Download this dataset and tell me the file size, SHA-256, and average speed."
* "Verify the existing file against SHA-256 `3f9a...` before I overwrite it."
* "Download every URL in `queue.txt` into `D:\Downloads`, keep going if one fails, and cap bandwidth at 2 MB/s." → batch + `--limit-rate`.
* "Is an `.m3u8` URL supported?" → No: HLS needs a streaming tool, not this skill.

## Legal and authorized use

Download only content you own, that is licensed to you, or that you are otherwise
authorized to fetch (public datasets, open-source release assets, permissively licensed
media). Respect the source site's terms of service, robots policy, rate limits, and
copyright. Do not use this skill to bypass paywalls, authentication, DRM, or access
controls, and do not use `--insecure` or custom headers to defeat security controls. You
remain responsible for what you download and redistribute.

## Deeper diagnosis

If the exit code and `error.code` do not tell you enough, read
`references/troubleshooting.md` before retrying: state-file anatomy (including adaptive
split/rebalanced segments), recovery recipes, lock recovery,
HTTP 401/403/404/416/429/5xx, TLS/proxy/DNS failures, hash/size
mismatches, disk space, batch failure isolation, bandwidth-limiter behavior, long paths,
and known limitations.
