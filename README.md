# multithread-download — developer README

**Dev-facing only — this file is not installed with the skill.** The installed,
agent-facing operating manual is [SKILL.md](SKILL.md); the frozen CLI/JSON/behavior
specification is [CONTRACT.md](CONTRACT.md) (also not installed).

Cross-platform stdlib-only Python downloader that probes HTTP(S) servers, splits files
into parallel Range segments, checkpoints per-segment resume state, verifies size and
SHA-256, and atomically installs the finished file. Version 1.2.0 adds an adaptive
throughput-based scheduler (`--adaptive`), a process-wide bandwidth limiter
(`--limit-rate`), and a sequential batch queue (multiple URLs and/or `--urls-file`,
`--fail-fast`).

## Why stdlib-only Python

* **Zero-install portability.** The skill must work on any machine that has Python 3.8+ on
  `PATH`: no `pip install`, no virtualenv, no build step, no network access needed just to
  install the tool. `python -S -c "import ..."`-style checks already prove the point.
* **No dependency drift or supply chain.** The machine may be offline, behind a proxy, or
  have a broken package index. `urllib`/`http.client`, `threading`, `hashlib`, `json`,
  `argparse`, `ssl`, `os` are enough for everything the contract requires.
* **Behavior is explicit and auditable.** Probe, retry policy, range validation, state
  format, and atomic finalize are all in one readable file rather than hidden inside a
  library, which is what the verification task and future maintenance depend on.
* **Deterministic on Windows.** No compiled extras; UTF-8 handling and signals are handled
  by our own code, so cp936 consoles and `terminate()` behave predictably.

## Project layout

```text
多线程下载/
  SKILL.md                    # installed: agent operating manual (frontmatter + instructions)
  references/
    troubleshooting.md        # installed: state anatomy, recovery, HTTP/TLS/disk/path guidance
  scripts/
    download.py               # installed: the entire downloader, stdlib only
  tests/                      # dev only
    test_server.py            # deterministic ThreadingHTTPServer fixture endpoints
    test_downloader.py        # stdlib unittest suite (CLI subprocess, no real network)
    e2e_real.py               # opt-in real-network E2E checks
    run.py                    # unittest discovery entry point
  README.md                   # dev only (this file)
  CONTRACT.md                 # dev only, frozen contract / single source of truth
```

Order of authority: `CONTRACT.md` → `scripts/download.py` → `tests/` → `SKILL.md` /
`references/`. Documented flags, exit codes, JSON fields, and artifacts must match the
contract exactly; never invent options or output fields in the docs.

## Local test suite

Deterministic, no external network, local `ThreadingHTTPServer` on `127.0.0.1:0`:

```powershell
cd "D:\Progect\插件开发\多线程下载"
python tests/run.py
```

Expected: all tests pass in a few minutes (the suite is hermetic; no external network).
Tests spawn `download.py` via `sys.executable` with
`--progress never --quiet --json` where determinism matters, and run in unique temp
directories.

## Real-network E2E (opt-in)

Exercises real Range servers (OVH, Cloudflare, GitHub raw) that the local fixture cannot
fully reproduce. Requires internet; not part of `python tests/run.py`:

```powershell
cd "D:\Progect\插件开发\多线程下载"
python tests/e2e_real.py
```

## Install / update

Installed skill target: `C:\Users\lzy\.dsh\skills\multithread-download`.

Only `SKILL.md`, `scripts/`, and `references/` are installed. `tests/`, `README.md`,
`CONTRACT.md`, and `__pycache__` stay in the dev tree.

Exact install (PowerShell, full replacement):

```powershell
$src = "D:\Progect\插件开发\多线程下载"
$dst = "C:\Users\lzy\.dsh\skills\multithread-download"

if (Test-Path $dst) { Remove-Item -Recurse -Force $dst }
New-Item -ItemType Directory -Force -Path "$dst\scripts", "$dst\references" | Out-Null
Copy-Item -Force "$src\SKILL.md" "$dst\SKILL.md"
Copy-Item -Force "$src\scripts\*" "$dst\scripts\"
Copy-Item -Force "$src\references\*" "$dst\references\"
```

Verify the installed copy:

```powershell
$DL = Join-Path $dst "scripts\download.py"
python -S $DL --version
python -S $DL --help
Test-Path "$dst\tests"        # must print False
Test-Path "$dst\CONTRACT.md"  # must print False

# Catalog discovery check (same parser/validation as the skill provider):
node C:\Users\lzy\.dsh\skill-tools\verify-catalog.js
```

The catalog check should report no provider warnings and list
`multithread-download` among the valid skills. The verifier's built-in expected list may
not name a brand-new skill; the "other valid skills in root" line is sufficient evidence
that it loads.

### Reinstall / update flow

1. Edit files under `D:\Progect\插件开发\多线程下载` only.
2. Run `python tests/run.py`; run `python tests/e2e_real.py` when network/probe/resume
   behavior changed.
3. Re-run the exact install block above (it deletes and recopies the installed tree, so
   stale files from older versions cannot survive).
4. Re-run the verification commands (`--version`, `--help`, `Test-Path` checks, catalog).
5. Smoke-test the installed copy, not the dev copy:
   `python -S "$dst\scripts\download.py" "<url>" -d "$env:TEMP\mtd-smoke" --json`, then
   `--clean`. Confirm a second run reports `already_exists` (exit 0).

## Design notes

* **Probe.** HEAD first, then `GET Range: bytes=0-0`. Range support requires a real `206`
  with a parseable `Content-Range`; a missing `Accept-Ranges` header must *not* disable
  ranges (some CDNs omit it but answer 206). `200`, unknown length, or chunked ⇒ single
  stream. Probe bodies are closed after the first byte. Up to 10 redirects are followed and
  the final URL is recorded; 429/5xx probes retry up to 3 attempts with backoff and
  `Retry-After`.
* **Plan.** `effective = min(n, max(1, total // min_chunk_size))`; the effective value is
  stored/reported as `connections` and is the active cap (with `--adaptive`, congestion
  backoff can lower it further at runtime without rewriting the state). Segments are
  half-open; `--min-chunk-size` (now "smallest initial segment") clamps how many segments a
  small file is planned into. A fresh `--adaptive` download starts with
  `max(1, effective // 2)` segments instead. Free disk space is checked when the total is
  known. Filename: `Content-Disposition` (RFC 5987 and quoted forms), else final-URL
  basename, else `download`; only the basename is used, Windows invalid characters and
  reserved names are handled, trailing dots/spaces stripped, capped at 150 chars.
  Destination directories are created only when a real transfer starts.
* **Transfer.** Multi mode preallocates `.part`; each worker writes through its own
  unbuffered handle at absolute offsets. `done` advances only after the OS write returns,
  so a killed process can never claim bytes it did not write. Retries network errors, 408,
  429, and 5xx with exponential backoff + jitter and `Retry-After`; never retries
  401/403/404/410. With `--adaptive`, each retryable failure is also reported to the
  manager, which applies congestion backoff. State is checkpointed atomically about twice a
  second; the progress reporter doubles as the lock heartbeat.
* **Adaptive scheduler (`--adaptive`).** `-n` is the active-concurrency cap: a fresh
  download starts with `max(1, effective // 2)` segments and no more than the cap run at
  once. The manager samples per-segment throughput from 0.2 s snapshots and asks the
  **slowest active** segment (fallback: largest remaining range) to split at its next
  64 KiB block boundary; the owning worker keeps the first half of its remaining range
  (`split = position + remaining // 2`) and a new worker takes the second half. When the
  estimated remaining time drops below 3 s it bursts several splits at once (fast ramp).
  Late-phase rebalancing means finished workers free slots that split lagging segments or
  start waiting ones, so persisted segments can exceed `-n` — bounded by
  `min(4096, max(16, 8 × n))` — while concurrent workers never exceed the (possibly
  congestion-reduced) cap. Guards: a split needs ≥ `2 × 512 KiB` remaining,
  bytes are never duplicated, and state snapshots are taken under the manager lock, so the
  saved list is always a valid contiguous partition. Retries never split. `--dry-run`
  reports the initial segment count in `plan.segments` and the effective cap in
  `connections`; adaptive is ignored for single-stream downloads (`--no-range`,
  non-Range/chunked, unknown length).
* **Congestion backoff (`--adaptive` only).** Retryable failures (network errors, 408, 429,
  5xx) are reported to the manager; three within 10 s lower the active cap by one (minimum
  1), pause splits for 15 s, and print an informational
  `congestion detected; lowering adaptive connection cap to N` line (suppressed by
  `--quiet`). The reduction lasts for the run; running workers finish, bytes are not
  discarded, and resume is unaffected.
* **Bandwidth limiter (`--limit-rate`).** A single process-wide `RateLimiter` token bucket
  is shared by every segment and single-stream worker and across sequential batch files.
  `0` is unlimited; burst capacity is `min(rate, 1 MiB)`, i.e. up to one second of the rate
  capped at 1 MiB, so long-run throughput converges to the rate. `throttle()` waits on the
  stop event, keeping Ctrl+C/resume responsive.
* **Batch queue.** Positional URLs and `--urls-file` entries (UTF-8 with BOM tolerance, one
  URL per line, `#` comments, CRLF fine) are collected into one ordered list. A single URL
  keeps the single-file path; more than one runs `_run_batch`: per-file probe/target/lock/
  state/retries, sequential continue-on-error, optional `--fail-fast` (remaining URLs
  reported `skipped`), one shared stop/interrupt handler and one limiter. `-o`/`--clean`
  are rejected as usage errors for batches; `--json` emits the batch envelope
  (`ok`, `status: "batch"`, `urls`, `succeeded`, `failed`, `skipped`, `duration_seconds`,
  `files`); exit code is `0` only when everything succeeded with nothing skipped, else the
  first failing file's code (`130` if interrupted before any failure). Per-file `.part*`
  state means rerunning the batch resumes interrupted files individually.
* **Resume.** A `.part` plus valid state with matching total and strong ETag (or
  Last-Modified when no ETag) resumes each segment at `start + done` with `If-Range`; the
  `206` and `Content-Range` start are validated and short `206` bodies are looped. Adaptive
  split layouts are resumed exactly as stored (they are ordinary contiguous segments, even
  above a later `-n`). On identity change or loss of Range support, partial artifacts are
  discarded and the transfer restarts (`restarted: true`). A mid-transfer `200` aborts as
  `range_lost` with state preserved; the next run restarts single-stream.
* **Finalize.** Total size is verified and SHA-256 computed (unless `--no-hash`); a
  mismatch sets `verification_failed`, keeps the partial state, exits `4`, and never
  touches the final path. Success path: `fsync` then `os.replace(part, final)`, delete
  state/lock, emit the summary/JSON.
* **Lock.** Created with `O_EXCL`. A lock whose PID is dead is reclaimed automatically
  (this is what makes Windows kill-and-resume work); a live PID exits `6`. `--no-lock`
  opts out.
* **Signals.** SIGINT/SIGTERM set a stop event, checkpoint state, exit `130`, and keep the
  artifacts so a rerun resumes.
* **Security/encoding.** `http`/`https` only, TLS verification on by default.
  `Authorization`, `Cookie`, and `Proxy-Authorization` are stripped when a redirect changes
  origin (scheme, host, or port); HTTPS→HTTP downgrades warn. Secret header values are
  never printed. stdout/stderr are forced to UTF-8 with `errors="replace"` and the progress
  UI is ASCII, while JSON may carry non-ASCII paths (cp936-safe). One download per output
  path at a time.
* **`--clean`.** Offline removal of `<out>.part`, `.part.json`, `.part.json.tmp`, and the
  lock only when its PID is dead. Never removes the final file. Because it is offline it
  resolves the target from the URL plus `-o`/`-d`; a filename that would come from
  `Content-Disposition` is not known without a probe, so an explicit `-o` (or inspecting
  the JSON `removed` list) is the reliable contract for cleaning such targets.
