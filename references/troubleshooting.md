# Troubleshooting — `multithread-download`

Read failure data in this order: **exit code** → **`--json` `error.code` / `error.message`**
→ **stderr** → the partial artifacts next to the target. For a batch, read the envelope's
`files[]` entries and their per-file `error` objects. Use `-v` for a debug log on stderr
(secret header values are redacted), and `--help` as the authoritative flag list.

Commands below reuse the variables from `SKILL.md`:

```powershell
$SkillDir = "C:\Users\lzy\.dsh\skills\multithread-download"  # base directory from the skill tool
$DL = Join-Path $SkillDir "scripts\download.py"
```

## 1. Artifacts and state-file anatomy

A download creates these files next to the final output, for target `<out>`:

| Artifact | Purpose |
|---|---|
| `<out>` | Final file. Created only by atomic replace after size/hash verification. |
| `<out>.part` | Partial data: preallocated at full size in multi mode, growing in single mode. |
| `<out>.part.json` | Resume state (segment progress, identity validators, path). |
| `<out>.part.lock` | Single-writer lock: `{"pid": <int>, "started": "<ISO-8601>"}`; heartbeat is the file mtime. |
| `<out>.part.json.tmp` | Transient atomic state write. Ignore it; a stale one is harmless. |

The lock is **not** resume state: it is released on every clean exit — including exits `3`,
`4`, and `5` — and is normally absent afterwards. What a rerun resumes from is
`<out>.part` plus `<out>.part.json`. Only a forcibly killed process leaves a lock behind;
the next run reclaims it because the recorded PID is dead.

Multi-mode state (fields are exact):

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

* Segments are half-open `[start, end)`; `done` is the number of bytes already written for
  that segment, so resume starts each worker at `start + done`.
* With `--adaptive`, `segments` can grow during a run — including late-phase
  rebalancing, when finished workers free slots that split lagging segments — and entries
  may be non-uniform in size. They always form a contiguous, non-overlapping partition
  (`done <= end - start`); the total persisted count can exceed `-n`, bounded by
  `min(4096, max(16, 8 × n))`.
* The `connections` field is the planned/effective active cap. Adaptive congestion backoff
  can lower the runtime cap below it without rewriting the state, and after a rerun with a
  lower `-n` it can be smaller than the stored segment count. A stored layout is resumed
  exactly as stored; segments beyond the current cap wait their turn in the worker pool.
* A resume is accepted only when the state matches the current server identity: same
  total size plus a strong `etag` — or `last_modified` when no ETag exists. If the server
  changed, artifacts are discarded and the download restarts (`restarted: true`).
* `supports_range: false` means single-stream mode. Single-stream state is
  `{"version":1,"mode":"single","url":...,"final_url":...,"path":...,"total_size":<int|null>,
  "bytes":<int>,"created_at":...,"updated_at":...}` and is **not resumable**.
* `verification_failed: true` marks a partial whose size or SHA-256 check failed. The final
  path was not touched; the next run must not reuse this partial blindly — reset with
  `--clean`.

Do not hand-edit these files. Do not delete them to "fix" a problem; the supported reset
is `--clean`.

## 2. Recovery recipes

| Situation | Action |
|---|---|
| Interrupted (exit `130`, or a forcibly killed process) | Rerun the **identical** command; it resumes. |
| Exit `3` after network trouble | Rerun the identical command once; state is kept. |
| Stale/corrupt state, wrong URL, changed target | `--clean`, then download again. |
| Final file exists and is complete | Nothing: a matching size returns `already_exists`, exit `0`. |
| Final file exists, need a fresh copy | `--overwrite`. |
| Verification failure (exit `4`, hash or size) | `--overwrite` to download a fresh copy (it replaces the final file and discards partial state), or `--clean` first. A plain rerun re-verifies the same bad partial and exits `4` again. |
| `range_lost` error | State preserved; rerun the identical command — it restarts single-stream automatically. |
| `restarted: true` in JSON | Server identity changed; automatic, no action needed. |
| Repeated retryable errors, or `congestion detected; lowering adaptive connection cap to N` on stderr | Adaptive congestion backoff fired: three retryable failures (network/408/429/5xx) within 10 s lowered the cap for the rest of the run. Let it finish; rerun with a lower `-n` if the host keeps limiting. |
| One URL in a batch failed while the others continued | Expected: the queue continues and the process exit code is the first failure's code. Inspect `files[]`; rerun the same batch to resume interrupted/failed files. |
| Batch refused with "-o/--output can only be used with a single URL" | `-o` and `--clean` are single-URL only; use `-d DIR` for batches. |
| `--limit-rate` seems slower than expected | Bursts are at most 1 s of the rate (≤1 MiB), so the average settles at the configured rate on longer transfers; a batch shares the same cap, so per-file speed is lower. |
| Download claims success but you want certainty | `Get-FileHash "<out>" -Algorithm SHA256` and compare with the published hash. |

```powershell
# Resume: same URL, same destination, same options.
python $DL "https://example.com/file.bin" -d "D:\Downloads" --json

# Reset only the partial artifacts (offline; the final file is not removed).
python $DL "https://example.com/file.bin" -d "D:\Downloads" --clean

# Replace an existing final file with a fresh download.
python $DL "https://example.com/file.bin" -d "D:\Downloads" --overwrite --json
```

`--clean` removes `<out>.part`, `<out>.part.json`, `<out>.part.json.tmp`, and the lock
only when its PID is not alive. A live lock makes it exit `6`. It runs without network
access, so it derives the target from the URL plus `-o`/`-d` — a filename that came from
the server's `Content-Disposition` is not known offline. If the download was named that
way, pass the exact `-o` path to `--clean`, or confirm what was removed via the JSON
`removed` list.

## 3. Lock recovery — exit `6`, `error.code: "locked"`

The lock guarantees one download per output path at a time; it is not an error in the
downloader.

1. Inspect the lock: `Get-Content "D:\Downloads\file.bin.part.lock"`.
2. Check the PID: `Get-Process -Id <pid> -ErrorAction SilentlyContinue`.
3. **Alive** → another download is running: wait for it to finish. Do not kill or delete
   anything unless you know that process is yours to stop.
4. **Dead** → just rerun the identical command. A lock whose PID is dead is reclaimed
   automatically; this is what makes kill-and-resume on Windows work.
5. If a dead lock somehow persists, `--clean` removes it. Manual deletion of
   `.part.lock` is never the recommended fix — it can hide a real concurrency bug.
6. `--no-lock` skips locking entirely; use it only when you are certain no other process
   writes the same target and the target is not being resumed concurrently.

## 4. HTTP status responses

| Response | Typical `error.code` | Meaning / action |
|---|---|---|
| `401` | `http_error` | Missing/expired credentials. Re-supply an authorized direct URL with `-H "Authorization: ..."` (and possibly `--referer`). If it is a paywalled paper, stop and use `nature-downloader`. |
| `403` | `http_error` | Access denied: hotlink protection, WAF, wrong referer/UA. Try `--referer` and a matching `--user-agent`; ask the user for an authorized direct link. Do not try to defeat access controls. |
| `404`, `410` | `http_error` | URL is gone. These are **not retried** by design; obtain a fresh link. |
| `408` | `timeout` / `http_error` | Request timeout; retried automatically. Raise `--timeout` / `--retries` if it persists. |
| `416` mid-transfer | `range_rejected` | Range not satisfiable: stale partial state, changed remote file, or a proxy mangling `Range`. Rerun with `--clean` or `--overwrite`; if it repeats, force `--no-range`. A `416` during the probe is not an error — the downloader falls back to single stream. |
| `429` | `http_error` | Rate limited: retried with backoff and `Retry-After`. If it persists, lower `-n` (for example `-n 2`), wait, and retry fewer times concurrently. With `--adaptive`, repeated 429/5xx/timeouts also trigger automatic congestion backoff (see §9). |
| `5xx` | `http_error` | Server-side failure: retried with exponential backoff. Persistent 5xx is not fixable locally; wait or find a mirror. |
| `200` mid-transfer | `range_lost` | The server dropped Range support mid-flight. State is kept; rerun restarts single-stream. Use `--no-range` if the server can never be trusted with ranges. |
| Range rejected during probe | — (automatic) | The server answers `400`/`403`/`405`/`406` to the range probe while HEAD works; the downloader silently switches to single stream. `--no-range` skips the probe entirely. |
| Redirects | — | Up to 10 are followed; `final_url` records where you ended up. `Authorization`, `Cookie`, and `Proxy-Authorization` are stripped when the redirect changes origin (scheme, host, or port), and HTTPS→HTTP downgrades warn. |

Other error codes from `--json`:

* `probe_failed` — both HEAD and the `GET Range: bytes=0-0` fallback failed; usually
  URL/DNS/TLS/proxy (see next section).
* `bad_url` / `usage` — fix the command; URL schemes must be `http` or `https`.
* `timeout` — raise `--timeout`, `--retries`, or reduce `-n`.
* `io_error` — local write failure: permissions, antivirus/indexer holding `.part`,
  file open elsewhere. Close handles and retry once.
* `unexpected` — run with `-v`, capture stderr, and treat the JSON `message` as the lead.

## 5. TLS, proxy, DNS

**TLS (`tls_error`).** Verification is on by default and stays on. Causes: system clock
skew, a corporate TLS-inspection proxy, a self-signed staging server, or an old Python.

```powershell
# Only when the user explicitly accepts the risk for this host:
python $DL "https://..." -d "D:\Downloads" --insecure --json
```

Prefer fixing trust: install the corporate root CA in the Windows certificate store, or
point Python at a CA bundle via `$env:SSL_CERT_FILE = "C:\certs\corp-ca.pem"`, then retry
without `--insecure`. Never disable verification for content where a tampered file matters
without the user's explicit agreement.

**Proxy.** Python's standard HTTP stack reads `HTTP_PROXY`, `HTTPS_PROXY`, and `NO_PROXY`
from the environment. Set them for the command, verify with `-v` that the request path is
the proxy, then rerun:

```powershell
$env:HTTPS_PROXY = "http://proxy.example.com:8080"
$env:HTTP_PROXY  = "http://proxy.example.com:8080"
$env:NO_PROXY    = "127.0.0.1,localhost"
python $DL "https://..." -d "D:\Downloads" --json
```

Percent-encode credentials and special characters in proxy URLs. A proxy can also block
`Range`, produce `416`/`range_rejected`, or buffer the whole file — if parallel mode
misbehaves only behind the proxy, use `--no-range`.

**DNS.** `probe_failed` with a hostname error is usually DNS:

```powershell
Resolve-DnsName example.com
Test-NetConnection example.com -Port 443
```

Check VPN/split-DNS, a hosts-file override, or a changed CDN hostname.

## 6. Hash and size mismatch — exit `4`

`verification_failed` and `size_mismatch` mean the bytes on disk do not match what the
server promised. The final file is **not** created and the partial is kept for diagnosis.

1. Re-check the expected checksum at the official source; a hash copied from a mirror or
   chat message is the most common cause.
2. Reset and retry once: `--overwrite` starts a clean download (replacing the final file
   if present); `--clean` followed by the normal command also works. A plain rerun simply
   re-verifies the same failed partial and exits `4` again.
3. If it mismatches again, the remote content or the network path is the problem. Compare
   `total_bytes` with the advertised size; try `--no-range` to rule out a Range bug; if it
   still fails, report the actual hash and do not install the file.
4. Existing final file plus `--sha256` mismatch exits `4` with a hint to use
   `--overwrite`; the file is incomplete, corrupt, or from another version.
5. `--no-hash` skips integrity checking. Do not use it for release artifacts unless the
   user explicitly wants speed over verification.

Independent check of a finished file:

```powershell
(Get-FileHash "D:\Downloads\file.bin" -Algorithm SHA256).Hash.ToLower()
```

## 7. Disk space — exit `3`, `error.code: "disk_space"`

* Multi mode preallocates `<out>.part` at the final size in the destination directory, so
  free space must cover the whole file plus a small safety margin (the planner keeps about
  16 MiB spare). A nearly full volume fails at plan time with `disk_space`.
* Check the target volume, not `C:`: `Get-PSDrive D` or `Get-Volume -DriveLetter D`.
* The final atomic replace happens in the same directory, so the partial and final file
  share one volume; no second copy of the full size is needed.
* To abandon a download and reclaim the preallocated space, use `--clean` (never delete
  `.part` by hand if you might want to resume).
* Avoid destinations on system/temp drives; prefer a data drive with headroom for the
  file plus normal growth.

## 8. Long paths, filenames, encoding

* Windows legacy path limit is 260 characters unless long-path support is enabled. Keep
  the destination root short (for example `D:\dl`); the derived filename is capped at 150
  characters but the directory path still counts toward the limit.
* Server-provided names are sanitized: invalid characters replaced, reserved device names
  (`CON`, `PRN`, `AUX`, `NUL`, `COM1-9`, `LPT1-9`) protected, trailing dots/spaces
  stripped. If the derived name is wrong or collides, pass `-o "D:\Downloads\name.ext"`.
* Two different URLs that derive the same filename in one directory will conflict on the
  second download; separate them with different `-d` directories or explicit `-o` paths
  (only one download per output path can run at a time).
* Chinese/space paths are fine when quoted. The downloader forces UTF-8 output; if a
  cp936/legacy console garbles Chinese in JSON, set
  `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8` and parse JSON rather than
  text. A garbled console is a display issue, not a download failure.
* Custom headers passed with `-H` must be Latin-1 (HTTP constraint). A non-Latin-1 header
  name or value is rejected as a usage error (exit `2`); percent-encode such values or
  keep them ASCII. Paths in `-o`/`-d` are unaffected and may contain Chinese.
* A malformed `--sha256` (not exactly 64 hexadecimal characters) is a usage error, exit
  `2`; the digest is case-insensitive.

## 9. Batch runs, adaptive congestion, and rate limiting

**Batch failures are isolated.** With several URLs, each file is a normal single-file
download with its own target, lock, state, and errors. The queue continues after a failed
file by default; `--fail-fast` stops and reports the remaining URLs as `skipped`. The
process exit code is `0` only when all succeeded and none were skipped, otherwise the first
failing file's exit code (`130` on interrupt). `--json` prints one envelope
(`status: "batch"`, `urls`/`succeeded`/`failed`/`skipped`, `files[]`); read the per-file
`error` objects inside `files[]`.

* Per-file resume: rerun the identical batch command. Interrupted files resume from their
  own `<out>.part*`, completed files report `already_exists`, and `--fail-fast` does not
  change what can resume.
* Two URLs that derive the same filename in one directory conflict (the second reports exit
  `5`); the rest of the batch continues. Give them distinct `-d` directories (batch `-o` and
  `--clean` are single-URL-only usage errors).
* An interrupted batch keeps every per-file partial state; the exit code is `130` unless an
  earlier file already set a failure code.
* Batch `--dry-run` probes each URL and writes nothing; a URL that cannot be probed still
  appears as a failed entry.

**Adaptive congestion.** With `--adaptive`, three retryable failures (network errors, 408,
429, 5xx) within 10 s lower the active connection cap by one (minimum 1) for the rest of
the run, pause splits for 15 s, and print
`congestion detected; lowering adaptive connection cap to N` on stderr (suppressed by
`--quiet`, visible by default and with `-v`). Running workers finish; no bytes are lost and
resume is unaffected. If the host keeps limiting, rerun with a lower `-n` instead of
fighting it. Late-phase rebalancing means the persisted `.part.json` segment count can
exceed `-n`; only concurrent workers are bounded by the cap.

**Bandwidth limiting (`--limit-rate`).** One process-wide token bucket is shared by all
segment/single-stream workers and by every file of a batch. `0` (default) is unlimited.
Burst is up to 1 s of the configured rate, capped at 1 MiB, so short transfers finish a
little early; the long-run average equals the rate. Throttle waits are interruptible, so
interrupt/resume still works. An invalid rate (for example `abc`) is an argparse usage
error, exit `2`, with no JSON. Behind a proxy or a server-side cap the effective speed may
be lower than configured.

`--urls-file` format: UTF-8 (BOM tolerated), one URL per line, blank lines and lines
starting with `#` ignored, CRLF fine; quote the path when it contains spaces or Chinese
characters.

## 10. Known limitations

* **Protocols:** `http`/`https` only. HLS (`.m3u8`), DASH (`.mpd`), FTP/SFTP, and
  torrent/magnet are unsupported — use `ffmpeg`, an FTP client, or a torrent client.
* **Access control:** no login flow, no JavaScript/captcha/anti-bot handling, no browser
  cookie import, no DRM or paywall bypass. Only direct authorized URLs plus headers you
  supply via `-H`/`--referer`. Paywalled/CNKI/publisher papers → `nature-downloader`;
  Drive/OneDrive share pages → browser or official sync client.
* **No built-in browser takeover:** the downloader never drives or imports a logged-in
  browser session to satisfy interactive logins, MFA, or JS challenges. For those, use the
  site's browser flow (or `nature-downloader` for papers) and hand this skill a direct,
  authorized URL.
* **Resume** requires server Range support with a stable identity (strong ETag, or
  Last-Modified). Single-stream transfers always restart from zero. Weak or missing
  validators can force a full restart on resume.
* **Adaptive mode** only applies to multi-connection (Range) downloads: with `--no-range`,
  a non-Range/chunked server, or an unknown length it is ignored and the transfer runs as
  a normal single stream. Congestion backoff is automatic but only reduces the cap for the
  current run.
* **Server quirks:** some servers cap per-IP connections or reject many ranges — lower
  `-n`, raise `--min-chunk-size`, or use `--no-range`. `--adaptive` never runs more than
  the active cap and lowers it after repeated retryable errors, but a hard per-IP limit
  still means lowering `-n` (or dropping `--adaptive`).
* **Batch is sequential only:** one URL at a time, in input order; no parallel batches, no
  per-file header/rate overrides (options apply to the whole batch), and no scheduling or
  daemon behavior.
* **Bandwidth limiting is process-wide only:** `--limit-rate` caps the aggregate; there is
  no per-file or per-connection throttle and no bandwidth scheduler.
* **Proxy configuration** is environment-based (see §5); there is no proxy CLI flag.
* **Lock scope:** one download per output path. Do not run two downloads writing the same
  final path; the second exits `6` unless the first is dead.
* **`--insecure`** only disables certificate verification; it does not fix connectivity and
  should be an explicit, last-resort opt-in.
* **State format** is version `1`. Hand-edited state is unsupported; use `--clean` to
  reset.
