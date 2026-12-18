# MTD CLI Contract (schema 2)

`mtd` is the command-line front end of the shared Rust engine. The JSON envelope is versioned with `CONTRACT_SCHEMA = 2`. Fields may be added in a backwards-compatible release; a removed or changed field requires a new schema.

## Invocation

```powershell
mtd [URL ...] [--urls-file PATH ...] [-d DIR | -o PATH] [options] [--json]
```

- `URL` accepts one or more `http://` or `https://` URLs. A single URL is a single-file job; more than one is a batch.
- `--urls-file PATH` adds URLs from a UTF-8 file, one per line. Empty lines and lines beginning with `#` are skipped; a UTF-8 BOM is accepted. May be repeated.
- With one URL, `-o/--output` is an exact file path or an existing directory. `-d/--dir` is always a directory. If neither is given, the current directory is used. These flags are mutually exclusive.
- With several URLs only `-d`, `--jobs`, `--conflict`, `--limit-rate`, and shared download options apply. `-o`, `--sha256` and legacy `--overwrite` require a single URL. Use `--conflict overwrite` for a batch.
- `--clean` and `--dry-run` require exactly one URL.

## Options

| Option | Meaning |
|---|---|
| `-n, --connections N` | Parallel connections per URL, 1–32 (default 8). Range availability may lower the actual count. |
| `--adaptive` | Enable throughput-driven adaptive splitting (requires Range). |
| `--min-chunk-size SIZE` | Minimum initial segment (default `1MiB`); accepts B, K, M, G and IEC-style suffixes. |
| `--no-range` | Force one stream. |
| `--timeout SECONDS` | Connect/read timeout per request, positive finite (default 30). |
| `--retries N` | Retries per failed request/segment (default 5). |
| `-H, --header 'Name: value'` | Repeatable request header. Header names are validated; newlines in values are refused. Never printed by normal diagnostics. |
| `--user-agent UA`, `--referer URL` | Convenience headers overriding defaults. |
| `--limit-rate RATE` | Process-wide *shared* bandwidth cap for all jobs and workers; e.g. `500K`, `2M`; `0` = unlimited. |
| `--proxy URL`, `--insecure` | Explicit HTTP proxy, or disable TLS verification (use only deliberately). Standard proxy environment variables are also honoured. |
| `--sha256 HEX` | Expected final SHA-256 (64 hex chars), single URL only. A mismatch fails with code 4; final file is not published. |
| `--no-hash` | Skip final digest; default computes SHA-256 even without an expected value. |
| `--conflict POLICY` | When final target exists: `error` (default), `overwrite`, `rename`, `skip`. |
| `--overwrite` | Legacy single-URL spelling for overwrite. Conflicts with an explicit `--conflict`. |
| `--clean` | With one URL/target, delete that target's `.part`, `.part.json`, and safe lock artifacts after confirming no live engine owns it. Never deletes the final file or directories. |
| `--dry-run` | Probe and print a plan without creating the target or state. |
| `--no-lock` | Disable per-target locking; only for targets known to be exclusive. |
| `--progress auto\|always\|never` | Progress goes to stderr only. `auto` is throttled and hidden when stderr is not a TTY; `always` every 500ms; `never` none. |
| `--json` | Print exactly one JSON object on stdout. Human diagnostics may go to stderr. |
| `-q, --quiet`, `-v, --verbose` | Suppress normal human detail / add phase, retry and warning detail. Diagnostics never include request-header values. |
| `--jobs N` | Batch jobs downloaded simultaneously, 1–16 (default 1). Workers and limit are process-wide. |
| `--fail-fast` | Do not start new URLs after the first failure; already-running URLs finish. |

`--help` and `--version` are standard. Argument errors exit 2; with `--json` the normal error object is emitted.

## Result JSON

### Single file

```json
{
  "ok": true,
  "status": "downloaded",
  "url": "https://example.com/file.bin",
  "final_url": "https://cdn.example.com/file.bin",
  "path": "D:\\Downloads\\file.bin",
  "total_bytes": 1048576,
  "bytes": 1048576,
  "sha256": "64 lowercase hex characters",
  "connections": 8,
  "range_supported": true,
  "resumed_from_bytes": 0,
  "restarted": false,
  "duration_seconds": 1.25,
  "error": null,
  "plan": null,
  "removed": [],
  "warnings": []
}
```

- `status` is one of `downloaded`, `resumed`, `already_exists`, `skipped`, `dry_run`, `cleaned`, `interrupted`, `error`.
- On failure `ok` is false and `error` is `{code, message, hint?}`. Codes include `bad_url`, `usage`, `http_error`, `network_error`, `timeout`, `tls_error`, `range_lost`, `range_unsupported`, `resource_changed`, `verification_failed`, `size_mismatch`, `target_exists`, `locked`, `io_error`, `interrupted`. The hint may name an action such as retrying, checking free space, or fixing a certificate.
- `connections` is the configured value when the transfer ended before it measured active connections. `range_supported` is null when unprobed. `plan` is present for a dry run and has `filename`, `path`, `total_bytes`, `mode`, `segments`, `connections`, `resumable`, `warnings`.
- `sha256` is null for dry-run/interrupted/failure or when `--no-hash`; for successful file downloads it is the digest of the final bytes, independently of whether an expected digest was supplied.
- `warnings` is optional in practice and may be absent when empty. Clients must ignore unknown fields.

### Batch

```json
{
  "ok": true,
  "status": "batch",
  "urls": 2,
  "succeeded": 2,
  "failed": 0,
  "skipped": 0,
  "duration_seconds": 3.1,
  "files": [ /* File results in input order */ ]
}
```

`files` is always in original input order, independent of completion timing. `skipped` counts files that were not downloaded because their target already existed under the skip policy or because `--fail-fast` / Ctrl+C prevented starting them. A policy skip is a successful outcome; an interrupted/not-started file has `ok=false` and its own `error`. Client code should inspect each entry.

### Clean

`--clean --json` returns a single File result with `status: "cleaned"`, `ok: true`, and `removed: [absolute paths...]` for the removed intermediate files. It never removes a final file.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | All requested transfers succeeded, or the target was skipped by policy / already exists. |
| 2 | Invalid arguments or URL. |
| 3 | Network, HTTP, disk, lock-free transfer failure or another transfer error not listed below. |
| 4 | SHA-256 mismatch or size mismatch. |
| 5 | Final target exists and policy is `error`. |
| 6 | Target is locked by another live engine writer. |
| 130 | Interrupted by Ctrl+C / pause. Partial data and state are retained for resume. |

For a batch, a failed file produces the exit code of its first concrete failure (in completion order), and 130 when all outstanding work was interrupted. A policy skip does not fail the batch. `--fail-fast` only stops starting new work.

## State and interruption

- Files are written only to a target-owned `.part` file; the final path appears only after length/digest checks and atomic publication. `.part.json` is a private, atomically replaced checkpoint. Do not hand-edit it.
- Re-run the same URL with the same target to resume. A valid strong validator and matching layout are required; otherwise the engine restarts safely or reports why it cannot.
- Ctrl+C pauses running workers: data is flushed, checkpoints are written, and the program exits 130. A second interrupt exits immediately; the latest checkpoint remains resumable.
- `--clean` may be refused with code 6 if a live writer owns the target. It requires the same URL/target derivation as the original download. Intermediate files may include `.part.json.tmp` remnants after a crash and are safe to remove only when no writer owns the target.
- Old v1 `.part.json` files are read conservatively where the shape can be validated; they are never trusted purely because they exist. See `references/troubleshooting.md`.

## Compatibility

`--help`, `--json`, explicit targets and exit-code classes replace the v1 assumption that a caller inspects `.part.json` for progress. The engine no longer emits `download_failed` as a catch-all: use the structured `code` and `hint`. `--jobs` and `--conflict` are new. Clients should prefer this contract over reading API internals or old Python stdout.
