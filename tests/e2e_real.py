#!/usr/bin/env python3
"""Opt-in *real network* end-to-end checks for ``multithread-download``.

These checks are intentionally not part of ``tests/run.py``: the default suite
is hermetic.  Run this manually when you changed networking/probe/resume code::

    python tests/e2e_real.py                 # all checks
    python tests/e2e_real.py --only ovh      # one group: ovh | kill | cloudflare | github
    python tests/e2e_real.py --keep-files    # keep downloaded payloads on failure

Every check prints a ``PASS``/``FAIL``/``SKIP`` line and the script exits
non-zero when any check fails.  Timeouts are generous (real networks are
slow); nothing is installed and only the standard library is used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
PROJECT_DIR = TESTS_DIR.parent
DOWNLOAD_PY = PROJECT_DIR / "scripts" / "download.py"

OVH_10MB = "https://proof.ovh.net/files/10Mb.dat"
CLOUDFLARE_2MB = "https://speed.cloudflare.com/__down?bytes=2097152"
GITHUB_RAW_SMALL = (
    "https://raw.githubusercontent.com/python/cpython/v3.12.0/README.rst"
)

TOTAL_CHECKS = 0
FAILED_CHECKS = 0


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def child_env() -> dict:
    env = os.environ.copy()
    for key in ("PYTHONIOENCODING", "PYTHONUTF8"):
        env.pop(key, None)
    env.setdefault("PYTHONUNBUFFERED", "1")
    return env


def base_args() -> list:
    return ["--progress", "never", "--quiet", "--json"]


def run_downloader(url: str, *args, timeout: float = 600.0, cwd: Path):
    argv = [sys.executable, str(DOWNLOAD_PY), url, *base_args(), *args]
    print("  $ %s" % " ".join(argv))
    started = time.monotonic()
    completed = subprocess.run(
        argv, capture_output=True, timeout=timeout, cwd=str(cwd), env=child_env()
    )
    elapsed = time.monotonic() - started
    stdout = completed.stdout.decode("utf-8", "replace")
    stderr = completed.stderr.decode("utf-8", "replace")
    if stderr.strip():
        print("  stderr: %s" % stderr.strip().splitlines()[-1][:300])
    print("  exit=%s in %.1fs" % (completed.returncode, elapsed))
    return completed.returncode, stdout, stderr, elapsed


def parse_json(stdout: str):
    try:
        return json.loads(stdout.strip())
    except (ValueError, TypeError):
        return None


def record(name: str, ok: bool, detail: str = "") -> None:
    global TOTAL_CHECKS, FAILED_CHECKS
    TOTAL_CHECKS += 1
    if not ok:
        FAILED_CHECKS += 1
    status = "PASS" if ok else "FAIL"
    print("[%s] %s%s" % (status, name, (": " + detail) if detail else ""))


def record_skip(name: str, detail: str) -> None:
    print("[SKIP] %s: %s" % (name, detail))


# ---------------------------------------------------------------------------
# checks
# ---------------------------------------------------------------------------


def check_ovh_parallel_vs_single(workdir: Path) -> None:
    print("\n== OVH 10 MB: 8-connection SHA-256 vs single-connection reference ==")
    single = workdir / "ovh-single.dat"
    code, stdout, stderr, _ = run_downloader(
        OVH_10MB, "--no-range", "-o", str(single), cwd=workdir
    )
    doc = parse_json(stdout)
    if code != 0 or doc is None or not single.is_file():
        record("ovh single-stream reference", False, "exit=%s stderr=%s" % (code, stderr[-300:]))
        return
    single_hash = sha256_file(single)
    record("ovh single-stream reference", True, "%d bytes sha256=%s" % (single.stat().st_size, single_hash[:16]))

    multi = workdir / "ovh-multi.dat"
    code, stdout, stderr, _ = run_downloader(
        OVH_10MB, "-n", "8", "-o", str(multi), cwd=workdir
    )
    doc = parse_json(stdout)
    ok = (
        code == 0
        and doc is not None
        and doc.get("ok") is True
        and multi.is_file()
        and multi.stat().st_size == single.stat().st_size
        and sha256_file(multi) == single_hash
        and doc.get("sha256") == single_hash
    )
    detail = "8-connection hash %s single hash %s" % (
        sha256_file(multi)[:16] if multi.is_file() else "missing",
        single_hash[:16],
    )
    if doc is not None:
        detail += " connections=%s range_supported=%s" % (
            doc.get("connections"),
            doc.get("range_supported"),
        )
    record("ovh 8-connection == single-connection", ok, detail)


def check_ovh_kill_resume(workdir: Path) -> str | None:
    print("\n== OVH 10 MB: kill at ~35%% then resume ==")
    out = workdir / "ovh-resume.dat"
    argv = [
        sys.executable,
        str(DOWNLOAD_PY),
        OVH_10MB,
        *base_args(),
        "-o",
        str(out),
    ]
    print("  $ %s" % " ".join(argv))
    proc = subprocess.Popen(
        argv, cwd=str(workdir), env=child_env(),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    state_path = Path(str(out) + ".part.json")
    deadline = time.monotonic() + 300.0
    interrupted = False
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            break
        try:
            state = json.loads(state_path.read_text(encoding="utf-8"))
            segments = state.get("segments") or []
            total = state.get("total_size") or 0
            done = sum(int(segment.get("done", 0)) for segment in segments)
            if total and done >= total * 0.35:
                proc.terminate()
                interrupted = True
                print("  killed at %d/%d bytes (%.0f%%)" % (done, total, 100.0 * done / total))
                break
        except (OSError, ValueError):
            pass
        time.sleep(0.02)
    if not interrupted:
        if proc.poll() is None:
            proc.terminate()
        proc.communicate(timeout=60)
        record_skip(
            "ovh kill at 35%",
            "download finished or was too fast to interrupt (%.1f MB in <%.1fs); "
            "rerun the check on a slower link" % (10.0, time.monotonic() - (deadline - 300.0)),
        )
        return None
    try:
        stdout, stderr = proc.communicate(timeout=120)
    except subprocess.TimeoutExpired:
        proc.kill()
        stdout, stderr = proc.communicate()
    print("  interrupted run exit=%s" % proc.returncode)
    state = None
    try:
        state = json.loads(state_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        pass
    if state is None:
        record("ovh interrupted state preserved", False, ".part.json missing/invalid")
        return None
    done_before = sum(int(segment.get("done", 0)) for segment in state.get("segments") or [])
    record(
        "ovh interrupted state preserved",
        done_before > 0,
        "state reports %d bytes done" % done_before,
    )

    code, stdout, stderr, elapsed = run_downloader(
        OVH_10MB, "-o", str(out), cwd=workdir
    )
    doc = parse_json(stdout)
    ok = code == 0 and doc is not None and doc.get("ok") is True and out.is_file()
    if ok:
        resolved_hash = sha256_file(out)
        reference = workdir / "ovh-single.dat"
        if reference.is_file():
            ok = sha256_file(reference) == resolved_hash
        detail = "resumed_from_bytes=%s hash=%s elapsed=%.1fs" % (
            (doc or {}).get("resumed_from_bytes"),
            resolved_hash[:16],
            elapsed,
        )
        record("ovh resume produces the correct SHA-256", ok, detail)
        return resolved_hash
    record("ovh resume produces the correct SHA-256", False, "exit=%s stderr=%s" % (code, stderr[-300:]))
    return None


def check_cloudflare_no_range(workdir: Path) -> None:
    print("\n== Cloudflare speed endpoint: no-Range fallback ==")
    out = workdir / "cloudflare.bin"
    code, stdout, stderr, _ = run_downloader(
        CLOUDFLARE_2MB, "-o", str(out), cwd=workdir
    )
    doc = parse_json(stdout)
    ok = (
        code == 0
        and doc is not None
        and doc.get("ok") is True
        and out.is_file()
        and out.stat().st_size == 2097152
    )
    detail = "status=%s range_supported=%s bytes=%s" % (
        (doc or {}).get("status"),
        (doc or {}).get("range_supported"),
        out.stat().st_size if out.is_file() else "missing",
    )
    record("cloudflare 2 MB download", ok, detail)


def check_github_raw(workdir: Path) -> None:
    print("\n== GitHub raw: small file with Range requests ==")
    single = workdir / "github-single.rst"
    code, stdout, stderr, _ = run_downloader(
        GITHUB_RAW_SMALL, "-n", "1", "-o", str(single), cwd=workdir
    )
    if code != 0 or not single.is_file():
        record("github raw download", False, "exit=%s stderr=%s" % (code, stderr[-300:]))
        return
    single_hash = sha256_file(single)
    multi = workdir / "github-multi.rst"
    code, stdout, stderr, _ = run_downloader(
        GITHUB_RAW_SMALL, "-n", "4", "-o", str(multi), cwd=workdir
    )
    doc = parse_json(stdout)
    ok = (
        code == 0
        and doc is not None
        and doc.get("ok") is True
        and multi.is_file()
        and sha256_file(multi) == single_hash
    )
    record(
        "github raw multi-connection == single hash",
        ok,
        "bytes=%d hash=%s range_supported=%s"
        % (
            multi.stat().st_size if multi.is_file() else -1,
            single_hash[:16],
            (doc or {}).get("range_supported"),
        ),
    )


# ---------------------------------------------------------------------------
# main
# ---------------------------------------------------------------------------


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Opt-in real-network E2E checks")
    parser.add_argument(
        "--only",
        action="append",
        choices=("ovh", "kill", "cloudflare", "github"),
        help="run only the given check group (repeatable; default: all)",
    )
    parser.add_argument(
        "--keep-files", action="store_true", help="keep the temp download directory"
    )
    args = parser.parse_args(argv)

    if not DOWNLOAD_PY.is_file():
        sys.stderr.write("ERROR: downloader not found: %s\n" % DOWNLOAD_PY)
        return 2

    groups = args.only or ["ovh", "kill", "cloudflare", "github"]
    workdir = Path(tempfile.mkdtemp(prefix="mtdl-e2e-"))
    print("E2E work directory: %s" % workdir)
    started = time.monotonic()
    try:
        if "ovh" in groups:
            check_ovh_parallel_vs_single(workdir)
        if "kill" in groups:
            check_ovh_kill_resume(workdir)
        if "cloudflare" in groups:
            check_cloudflare_no_range(workdir)
        if "github" in groups:
            check_github_raw(workdir)
    finally:
        elapsed = time.monotonic() - started
        if args.keep_files:
            print("\nKept work directory: %s" % workdir)
        else:
            shutil.rmtree(workdir, ignore_errors=True)

    print(
        "\nE2E summary: %d check(s), %d failed, %.1fs"
        % (TOTAL_CHECKS, FAILED_CHECKS, elapsed)
    )
    return 0 if FAILED_CHECKS == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
