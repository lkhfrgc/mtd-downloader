"""End-to-end tests for ``scripts/download.py`` against the local test server.

Run with::

    python tests/run.py            # from the project root
    python -m unittest test_downloader -v   # from tests/

Only the standard library is used and nothing here touches the real network:
every request goes to the in-process :class:`test_server.TestServer`.

The tests spawn the downloader as a real subprocess with
``--progress never --quiet --json`` so the JSON contract is exercised exactly
as an agent would use it.  All stdout/stderr is decoded strictly as UTF-8 --
the downloader is required to force UTF-8 regardless of ``PYTHONIOENCODING``.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.parse
from pathlib import Path

from test_server import (
    LAST_MODIFIED,
    ONE_MIB,
    TestServer,
    content_for,
    sha256_for,
)

TESTS_DIR = Path(__file__).resolve().parent
PROJECT_DIR = TESTS_DIR.parent
DOWNLOAD_PY = PROJECT_DIR / "scripts" / "download.py"

# The exact JSON object shape from CONTRACT.md.
RESULT_KEYS = {
    "ok",
    "status",
    "url",
    "final_url",
    "path",
    "total_bytes",
    "bytes",
    "sha256",
    "connections",
    "range_supported",
    "resumed_from_bytes",
    "restarted",
    "duration_seconds",
    "error",
}
SUCCESS_STATUSES = ("downloaded", "resumed", "already_exists", "dry_run", "cleaned")
BATCH_RESULT_KEYS = {
    "ok",
    "status",
    "urls",
    "succeeded",
    "failed",
    "skipped",
    "duration_seconds",
    "files",
}
KNOWN_ERROR_CODES = {
    "bad_url",
    "usage",
    "probe_failed",
    "http_error",
    "tls_error",
    "timeout",
    "range_lost",
    "range_rejected",
    "verification_failed",
    "size_mismatch",
    "target_exists",
    "locked",
    "disk_space",
    "io_error",
    "unexpected",
    "interrupted",
}

SERVER: TestServer | None = None


def setUpModule() -> None:  # noqa: N802 - unittest API
    global SERVER
    if not DOWNLOAD_PY.is_file():
        raise unittest.SkipTest("scripts/download.py does not exist yet: %s" % DOWNLOAD_PY)
    SERVER = TestServer().start()


def tearDownModule() -> None:  # noqa: N802 - unittest API
    global SERVER
    if SERVER is not None:
        SERVER.stop()
        SERVER = None


# ---------------------------------------------------------------------------
# helpers
# ---------------------------------------------------------------------------


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def shell_join(argv) -> str:
    parts = []
    for arg in argv:
        text = str(arg)
        if not text or re.search(r'[\s"]', text):
            parts.append('"%s"' % text.replace('"', '\\"'))
        else:
            parts.append(text)
    return " ".join(parts)


def _decode_output(raw: bytes, name: str, argv) -> str:
    if raw is None:
        return ""
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise AssertionError(
            "%s is not valid UTF-8 (%s); the downloader must force UTF-8 stdio.\n"
            "command: %s\nfirst 400 bytes: %r"
            % (name, exc, shell_join(argv), raw[:400])
        ) from exc


def read_json_file(path: Path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, ValueError):
        return None


def date_string() -> str:
    import datetime

    return datetime.datetime.now(datetime.timezone.utc).astimezone().isoformat()


_MODULE_CACHE: dict = {}


def load_downloader_module():
    """Import ``scripts/download.py`` as a module (for unit-level tests)."""
    name = "mt_downloader_under_test"
    if name in _MODULE_CACHE:
        return _MODULE_CACHE[name]
    spec = importlib.util.spec_from_file_location(name, DOWNLOAD_PY)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except Exception:
        del sys.modules[name]
        raise
    _MODULE_CACHE[name] = module
    return module


def find_callable(module, candidates):
    for name in candidates:
        func = getattr(module, name, None)
        if callable(func):
            return func
    return None


class Result:
    """Outcome of one downloader subprocess run."""

    def __init__(self, argv, returncode: int, stdout: str, stderr: str) -> None:
        self.argv = list(argv)
        self.returncode = returncode
        self.stdout = stdout
        self.stderr = stderr

    @property
    def command(self) -> str:
        return shell_join(self.argv)

    @property
    def json(self):
        text = (self.stdout or "").strip()
        try:
            return json.loads(text)
        except json.JSONDecodeError as exc:
            raise AssertionError(self.failure_message("stdout is not one JSON object")) from exc

    def failure_message(self, note: str) -> str:
        stderr_tail = "\n".join((self.stderr or "").splitlines()[-20:])
        return (
            "%s\ncommand: %s\nexit code: %s\n--- stdout ---\n%s\n--- stderr tail ---\n%s"
            % (note, self.command, self.returncode, self.stdout, stderr_tail)
        )


class DownloaderTestCase(unittest.TestCase):
    """Shared fixture: one local test server and one unique temp directory."""

    server: TestServer

    @classmethod
    def setUpClass(cls) -> None:
        if SERVER is None:
            raise unittest.SkipTest("local test server is not running")
        cls.server = SERVER

    def setUp(self) -> None:
        self.server.reset()
        self.tmp = Path(tempfile.mkdtemp(prefix="mtdl-"))
        self.addCleanup(self._cleanup_tmp)

    # -- fixture -----------------------------------------------------------

    def _cleanup_tmp(self) -> None:
        for _ in range(10):
            try:
                shutil.rmtree(self.tmp)
                return
            except FileNotFoundError:
                return
            except OSError:
                time.sleep(0.1)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def child_env(self, extra: dict | None = None) -> dict:
        env = os.environ.copy()
        for key in (
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "PYTHONIOENCODING",
            "PYTHONUTF8",
        ):
            env.pop(key, None)
        env["NO_PROXY"] = "127.0.0.1,localhost,::1"
        env["no_proxy"] = env["NO_PROXY"]
        if extra:
            env.update(extra)
        return env

    # -- invocation helpers ------------------------------------------------

    def run_raw(self, argv, timeout: float = 120.0, extra_env: dict | None = None) -> Result:
        start = time.monotonic()
        try:
            completed = subprocess.run(
                list(argv),
                capture_output=True,
                timeout=timeout,
                cwd=str(self.tmp),
                env=self.child_env(extra_env),
            )
        except subprocess.TimeoutExpired as exc:
            self.fail(
                "command timed out after %.0fs: %s\nstdout tail:\n%s\nstderr tail:\n%s"
                % (
                    timeout,
                    shell_join(argv),
                    _decode_output(exc.stdout or b"", "stdout", argv)[-2000:],
                    _decode_output(exc.stderr or b"", "stderr", argv)[-2000:],
                )
            )
        elapsed = time.monotonic() - start
        result = Result(
            argv,
            completed.returncode,
            _decode_output(completed.stdout, "stdout", argv),
            _decode_output(completed.stderr, "stderr", argv),
        )
        result.elapsed = elapsed
        return result

    def _run_argv(
        self,
        argv,
        timeout: float,
        extra_env: dict | None = None,
        cwd: str | None = None,
    ) -> Result:
        start = time.monotonic()
        try:
            completed = subprocess.run(
                argv,
                capture_output=True,
                timeout=timeout,
                cwd=cwd or str(self.tmp),
                env=self.child_env(extra_env),
            )
        except subprocess.TimeoutExpired as exc:
            self.fail(
                "command timed out after %.0fs: %s\nstdout tail:\n%s\nstderr tail:\n%s"
                % (
                    timeout,
                    shell_join(argv),
                    _decode_output(exc.stdout or b"", "stdout", argv)[-2000:],
                    _decode_output(exc.stderr or b"", "stderr", argv)[-2000:],
                )
            )
        result = Result(
            argv,
            completed.returncode,
            _decode_output(completed.stdout, "stdout", argv),
            _decode_output(completed.stderr, "stderr", argv),
        )
        result.elapsed = time.monotonic() - start
        return result

    def run_dl(
        self,
        url: str,
        *args,
        timeout: float = 120.0,
        extra_env: dict | None = None,
        quiet: bool = True,
        cwd: str | None = None,
    ) -> Result:
        return self.run_urls(
            [url],
            *args,
            timeout=timeout,
            extra_env=extra_env,
            quiet=quiet,
            cwd=cwd,
        )

    def run_urls(
        self,
        urls,
        *args,
        timeout: float = 120.0,
        extra_env: dict | None = None,
        quiet: bool = True,
        cwd: str | None = None,
    ) -> Result:
        """Run the downloader with one or more positional URLs (batch mode)."""
        base = ["--progress", "never", "--json"]
        if quiet:
            base.insert(2, "--quiet")
        argv = [sys.executable, str(DOWNLOAD_PY), *[str(url) for url in urls], *base, *args]
        return self._run_argv(argv, timeout, extra_env=extra_env, cwd=cwd)

    def start_download(self, url: str, *args, extra_env: dict | None = None):
        argv = [
            sys.executable,
            str(DOWNLOAD_PY),
            url,
            "--progress",
            "never",
            "--quiet",
            "--json",
            *args,
        ]
        proc = subprocess.Popen(
            argv,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=str(self.tmp),
            env=self.child_env(extra_env),
        )
        return proc, argv

    def finish_process(self, proc, argv, timeout: float = 30.0) -> Result:
        try:
            stdout, stderr = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            stdout, stderr = proc.communicate(timeout=timeout)
            self.fail("download process did not exit: %s" % shell_join(argv))
        return Result(
            argv,
            proc.returncode,
            _decode_output(stdout, "stdout", argv),
            _decode_output(stderr, "stderr", argv),
        )

    # -- URLs / paths ------------------------------------------------------

    def url_for(self, path: str) -> str:
        return self.server.url_for(path)

    def out_path(self, name: str) -> Path:
        return self.tmp / name

    # -- assertions --------------------------------------------------------

    def _validate_result_schema(self, doc: dict, result: Result) -> None:
        self.assertIsInstance(doc, dict, result.failure_message("JSON result is not an object"))
        expected = set(RESULT_KEYS)
        if doc.get("status") == "dry_run":
            expected.add("plan")
        elif doc.get("status") == "cleaned":
            expected.add("removed")
        self.assertEqual(
            set(doc),
            expected,
            result.failure_message("unexpected JSON result keys"),
        )
        self.assertIsInstance(doc["ok"], bool)
        self.assertIn(
            doc["status"], SUCCESS_STATUSES + ("error", "interrupted"),
            result.failure_message("unknown status"),
        )
        self.assertTrue(doc["url"] is None or isinstance(doc["url"], str))
        self.assertTrue(doc["final_url"] is None or isinstance(doc["final_url"], str))
        self.assertTrue(doc["path"] is None or isinstance(doc["path"], str))
        self.assertTrue(doc["total_bytes"] is None or isinstance(doc["total_bytes"], int))
        self.assertIsInstance(doc["bytes"], int)
        self.assertTrue(doc["sha256"] is None or isinstance(doc["sha256"], str))
        self.assertIsInstance(doc["connections"], int)
        self.assertTrue(doc["range_supported"] is None or isinstance(doc["range_supported"], bool))
        self.assertIsInstance(doc["resumed_from_bytes"], int)
        self.assertIsInstance(doc["restarted"], bool)
        self.assertIsInstance(doc["duration_seconds"], (int, float))
        self.assertGreaterEqual(doc["duration_seconds"], 0)
        if doc["sha256"] is not None:
            self.assertRegex(doc["sha256"], r"^[0-9a-f]{64}$")

    def assert_success(self, result: Result, statuses=SUCCESS_STATUSES) -> dict:
        self.assertEqual(
            result.returncode,
            0,
            result.failure_message("expected exit code 0 (success)"),
        )
        doc = result.json
        self._validate_result_schema(doc, result)
        self.assertIs(doc["ok"], True, result.failure_message("ok must be true"))
        self.assertIn(doc["status"], statuses, result.failure_message("unexpected success status"))
        self.assertIsNone(doc["error"], result.failure_message("error must be null on success"))
        return doc

    def assert_error(self, result: Result, exit_code: int, codes=None) -> dict:
        self.assertEqual(
            result.returncode,
            exit_code,
            result.failure_message("expected exit code %d" % exit_code),
        )
        doc = result.json
        self._validate_result_schema(doc, result)
        self.assertIs(doc["ok"], False, result.failure_message("ok must be false"))
        self.assertIn(doc["status"], ("error", "interrupted"))
        self.assertIsInstance(doc["error"], dict)
        code = (doc["error"] or {}).get("code")
        self.assertIn(code, KNOWN_ERROR_CODES, result.failure_message("unknown error.code"))
        if codes is not None:
            self.assertIn(code, codes, result.failure_message("unexpected error.code"))
        self.assertTrue(doc["error"].get("message"))
        return doc

    def assert_batch_envelope(self, result: Result, exit_code: int = 0) -> dict:
        """Validate the v1.2 batch JSON envelope from CONTRACT.md."""
        self.assertEqual(
            result.returncode,
            exit_code,
            result.failure_message("expected batch exit code %d" % exit_code),
        )
        doc = result.json
        self.assertEqual(
            set(doc), BATCH_RESULT_KEYS, result.failure_message("batch envelope keys drifted")
        )
        self.assertEqual(doc["status"], "batch")
        self.assertIsInstance(doc["ok"], bool)
        for key in ("urls", "succeeded", "failed", "skipped"):
            self.assertIsInstance(doc[key], int)
        self.assertIsInstance(doc["duration_seconds"], (int, float))
        self.assertIsInstance(doc["files"], list)
        self.assertEqual(
            doc["urls"],
            doc["succeeded"] + doc["failed"] + doc["skipped"],
            result.failure_message("batch counters do not add up"),
        )
        self.assertEqual(
            len(doc["files"]), doc["urls"] - doc["skipped"],
            result.failure_message("batch files/skipped mismatch"),
        )
        self.assertIs(
            doc["ok"],
            doc["failed"] == 0 and doc["skipped"] == 0,
            result.failure_message("batch ok flag inconsistent with counters"),
        )
        for file_doc in doc["files"]:
            self._validate_result_schema(file_doc, result)
        return doc

    def assert_downloaded(
        self,
        result: Result,
        out: Path,
        size: int | None,
        statuses=("downloaded", "resumed"),
    ) -> dict:
        doc = self.assert_success(result, statuses=statuses)
        self.assertTrue(out.is_file(), result.failure_message("final file %s is missing" % out))
        if size is not None:
            self.assertEqual(out.stat().st_size, size)
            self.assertEqual(sha256_file(out), sha256_for(size))
            if doc["total_bytes"] is not None:
                self.assertEqual(doc["total_bytes"], size)
            self.assertEqual(doc["bytes"], size)
        if doc["sha256"] is not None:
            self.assertEqual(doc["sha256"], sha256_for(size) if size is not None else doc["sha256"])
        return doc

    @staticmethod
    def assert_artifacts_cleaned(out: Path) -> None:
        suffixes = (".part", ".part.json", ".part.json.tmp", ".part.lock")
        for _ in range(15):
            leftovers = [str(out) + suffix for suffix in suffixes if os.path.exists(str(out) + suffix)]
            if not leftovers:
                return
            time.sleep(0.02)
        raise AssertionError("artifacts were not cleaned up: %r" % leftovers)

    # -- adaptive / partition helpers --------------------------------------

    def assert_contiguous_partition(
        self,
        segments,
        total: int,
        max_segments: int | None = None,
        min_segment_length: int | None = None,
        context: str = "",
    ) -> int:
        """Validate a ``.part.json`` segment list as a contiguous partition."""
        self.assertIsInstance(segments, list, "segments is not a list %s" % context)
        self.assertTrue(segments, "empty segment list %s" % context)
        if max_segments is not None:
            self.assertLessEqual(
                len(segments),
                max_segments,
                "segment count %d exceeds the -n cap %d %s"
                % (len(segments), max_segments, context),
            )
        position = 0
        done_total = 0
        for index, segment in enumerate(segments):
            self.assertIsInstance(
                segment, dict, "segment #%d is not an object %s" % (index, context)
            )
            for key in ("start", "end", "done"):
                self.assertIn(key, segment, "segment #%d is missing %r %s" % (index, key, context))
            start = segment["start"]
            end = segment["end"]
            done = segment["done"]
            self.assertIsInstance(start, int)
            self.assertIsInstance(end, int)
            self.assertIsInstance(done, int)
            self.assertEqual(start, position, "segments must stay contiguous %s" % context)
            self.assertLess(start, end, "segment #%d is empty %s" % (index, context))
            self.assertGreaterEqual(done, 0)
            self.assertLessEqual(done, end - start, "done lands outside segment #%d %s" % (index, context))
            if min_segment_length is not None:
                self.assertGreaterEqual(
                    end - start,
                    min_segment_length,
                    "tiny segment %d-%d created %s" % (start, end, context),
                )
            done_total += done
            position = end
        self.assertEqual(position, total, "segments must cover the whole payload %s" % context)
        return done_total

    def assert_multi_state_shape(
        self,
        state: dict,
        size: int,
        max_segments: int | None = None,
        min_segment_length: int | None = None,
    ) -> int:
        """Validate an interrupted multi-mode ``.part.json`` document."""
        self.assertIsInstance(state, dict, "partial state is not an object: %r" % (state,))
        for key in (
            "version",
            "mode",
            "url",
            "final_url",
            "path",
            "total_size",
            "etag",
            "last_modified",
            "supports_range",
            "connections",
            "segments",
            "created_at",
            "updated_at",
        ):
            self.assertIn(key, state, "state JSON is missing %r: %r" % (key, state))
        self.assertEqual(state["version"], 1)
        self.assertEqual(state["mode"], "multi")
        self.assertEqual(state["total_size"], size)
        self.assertIs(state["supports_range"], True)
        self.assertIsInstance(state["connections"], int)
        done_total = self.assert_contiguous_partition(
            state["segments"],
            size,
            max_segments=max_segments,
            min_segment_length=min_segment_length,
            context="in interrupted state",
        )
        self.assertGreater(done_total, 0, "an interrupted multi download must keep progress")
        self.assertLessEqual(done_total, size)
        return done_total

    # -- progress / interruption helpers -----------------------------------

    def wait_for_progress(
        self,
        proc,
        state_path: Path,
        total: int,
        fraction: float,
        timeout: float = 30.0,
        poll: float = 0.01,
    ):
        """Block until the partial state reports >= *fraction* of *total*."""
        deadline = time.monotonic() + timeout
        last_seen = 0
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                self.fail(
                    "download finished (exit %s) before it could be interrupted; "
                    "increase the payload size or lower ?bps=" % proc.returncode
                )
            state = read_json_file(state_path)
            if isinstance(state, dict):
                segments = state.get("segments") or []
                done = sum(int(segment.get("done", 0)) for segment in segments)
                last_seen = max(last_seen, done)
                if done >= int(total * fraction):
                    return done, state
            time.sleep(poll)
        self.fail(
            "no progress after %.1fs (last seen %d/%d bytes; state=%r)"
            % (timeout, last_seen, total, read_json_file(state_path))
        )

    def kill_and_verify(self, proc, argv) -> Result:
        proc.terminate()
        result = self.finish_process(proc, argv)
        self.assertNotEqual(
            result.returncode,
            0,
            result.failure_message("interrupted download must not exit 0"),
        )
        return result

    def dead_pid(self) -> int:
        proc = subprocess.Popen(
            [sys.executable, "-c", "pass"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=self.child_env(),
        )
        proc.wait(timeout=30)
        return proc.pid

    def localhost_redirect_available(self) -> bool:
        try:
            with socket.create_connection(("localhost", self.server.port), timeout=3):
                return True
        except OSError:
            return False


# ---------------------------------------------------------------------------
# Core transfer matrix
# ---------------------------------------------------------------------------


class TestTransferModes(DownloaderTestCase):
    def test_multi_connection_10mib_hash(self) -> None:
        size = 10 * ONE_MIB
        out = self.out_path("ten.bin")
        result = self.run_dl(self.url_for("/file/%d" % size), "-o", str(out))
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["status"], "downloaded")
        self.assertEqual(doc["connections"], 8)
        self.assertIs(doc["range_supported"], True)
        self.assertFalse(doc["restarted"])
        self.assertEqual(doc["resumed_from_bytes"], 0)
        self.assertEqual(doc["url"], self.url_for("/file/%d" % size))
        self.assertEqual(doc["final_url"], self.url_for("/file/%d" % size))
        self.assertEqual(
            os.path.normcase(doc["path"]), os.path.normcase(str(out.resolve()))
        )
        self.assert_artifacts_cleaned(out)
        segment_requests = [
            entry
            for entry in self.server.requests_for("/file/")
            if entry["range"] and entry["range"] != "bytes=0-0"
        ]
        self.assertEqual(len(segment_requests), 8, "expected one range request per segment")

    def test_single_connection_still_uses_segments(self) -> None:
        size = 2 * ONE_MIB
        out = self.out_path("one.bin")
        result = self.run_dl(self.url_for("/file/%d" % size), "-o", str(out), "-n", "1")
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["connections"], 1)
        self.assert_artifacts_cleaned(out)
        segment_requests = [
            entry
            for entry in self.server.requests_for("/file/")
            if entry["range"] and entry["range"] != "bytes=0-0"
        ]
        self.assertEqual(len(segment_requests), 1)

    def test_no_range_forces_single_stream(self) -> None:
        size = 3 * ONE_MIB
        out = self.out_path("single.bin")
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "--no-range"
        )
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["connections"], 1)
        plain_gets = [
            entry
            for entry in self.server.requests_for("/file/")
            if entry["method"] == "GET" and not entry["range"]
        ]
        self.assertTrue(plain_gets, "single-stream mode must issue a plain GET")
        self.assert_artifacts_cleaned(out)

    def test_connections_clamped_by_min_chunk_size(self) -> None:
        size = 5 * ONE_MIB
        out = self.out_path("clamped.bin")
        result = self.run_dl(
            self.url_for("/file/%d" % size),
            "-o",
            str(out),
            "-n",
            "8",
            "--min-chunk-size",
            "2MiB",
        )
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["connections"], 2)

        out2 = self.out_path("clamped2.bin")
        result2 = self.run_dl(
            self.url_for("/file/%d" % size),
            "-o",
            str(out2),
            "-n",
            "4",
            "--min-chunk-size",
            "512K",
        )
        doc2 = self.assert_downloaded(result2, out2, size)
        self.assertEqual(doc2["connections"], 4)

    def test_small_file_is_one_segment(self) -> None:
        size = 1000
        out = self.out_path("small.bin")
        result = self.run_dl(self.url_for("/file/%d" % size), "-o", str(out))
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["connections"], 1)

    def test_server_without_range_support(self) -> None:
        size = 2 * ONE_MIB
        out = self.out_path("norange.bin")
        result = self.run_dl(self.url_for("/norange/%d" % size), "-o", str(out))
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["status"], "downloaded")
        self.assertIs(doc["range_supported"], False)
        self.assertEqual(doc["connections"], 1)

    def test_chunked_response_unknown_length(self) -> None:
        size = ONE_MIB
        out = self.out_path("chunked.bin")
        result = self.run_dl(self.url_for("/chunked/%d" % size), "-o", str(out))
        doc = self.assert_success(result)
        self.assertTrue(out.is_file())
        self.assertEqual(out.stat().st_size, size)
        self.assertEqual(sha256_file(out), sha256_for(size))
        self.assertIs(doc["range_supported"], False)
        self.assertIn(doc["total_bytes"], (None, size))
        self.assertEqual(doc["bytes"], size)

    def test_redirect_is_followed(self) -> None:
        size = ONE_MIB
        target = "/file/%d" % size
        url = self.url_for("/redirect?to=" + urllib.parse.quote(target, safe=""))
        out = self.out_path("redirect.bin")
        result = self.run_dl(url, "-o", str(out))
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["url"], url)
        self.assertEqual(doc["final_url"], self.url_for(target))

    def test_unknown_content_length_sha_and_hash(self) -> None:
        size = ONE_MIB
        out = self.out_path("nohash.bin")
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "--no-hash"
        )
        doc = self.assert_success(result)
        self.assertIsNone(doc["sha256"])
        self.assertEqual(sha256_file(out), sha256_for(size))

    def test_dry_run_writes_nothing(self) -> None:
        size = 5 * ONE_MIB
        target_dir = self.tmp / "planned"
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-d", str(target_dir), "--dry-run"
        )
        doc = self.assert_success(result, statuses=("dry_run",))
        self.assertEqual(doc["status"], "dry_run")
        self.assertEqual(doc["connections"], 5)
        plan = doc.get("plan")
        self.assertIsInstance(plan, dict)
        for key in ("filename", "path", "segments", "total_bytes", "range_supported"):
            self.assertIn(key, plan)
        self.assertEqual(plan["total_bytes"], size)
        self.assertEqual(plan["segments"], 5)
        self.assertIs(plan["range_supported"], True)
        self.assertEqual(plan["filename"], "5242880")
        self.assertEqual(
            os.path.normcase(plan["path"]),
            os.path.normcase(str((target_dir / "5242880").resolve())),
        )
        self.assertFalse(target_dir.exists(), "--dry-run must not create directories")
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_destination_directory_and_derived_filename(self) -> None:
        size = 1000
        dest = self.tmp / "downloads"
        result = self.run_dl(self.url_for("/file/%d" % size), "-d", str(dest))
        doc = self.assert_success(result)
        expected = dest / "1000"
        self.assertTrue(expected.is_file(), result.failure_message("derived file missing"))
        self.assertEqual(sha256_file(expected), sha256_for(size))
        self.assertEqual(os.path.normcase(doc["path"]), os.path.normcase(str(expected.resolve())))

    def test_default_output_directory_is_cwd(self) -> None:
        size = 1000
        result = self.run_dl(self.url_for("/file/%d" % size))
        doc = self.assert_success(result)
        expected = self.tmp / "1000"
        self.assertTrue(expected.is_file(), result.failure_message("file not created in cwd"))
        self.assertEqual(sha256_file(expected), sha256_for(size))
        self.assertEqual(os.path.normcase(doc["path"]), os.path.normcase(str(expected.resolve())))

    def test_json_success_schema(self) -> None:
        size = 2 * ONE_MIB
        out = self.out_path("schema.bin")
        result = self.run_dl(self.url_for("/file/%d" % size), "-o", str(out), "-n", "2")
        doc = self.assert_success(result)
        self.assertEqual(
            set(doc),
            set(RESULT_KEYS),
            result.failure_message("success JSON keys drifted from CONTRACT.md"),
        )
        self.assertIs(doc["ok"], True)
        self.assertEqual(doc["status"], "downloaded")
        self.assertEqual(doc["total_bytes"], size)
        self.assertEqual(doc["bytes"], size)
        self.assertEqual(doc["sha256"], sha256_for(size))
        self.assertEqual(doc["connections"], 2)
        self.assertIs(doc["range_supported"], True)
        self.assertEqual(doc["resumed_from_bytes"], 0)
        self.assertIs(doc["restarted"], False)
        self.assertIsNone(doc["error"])


# ---------------------------------------------------------------------------
# Server-side failures / retries
# ---------------------------------------------------------------------------


class TestRetriesAndErrors(DownloaderTestCase):
    def test_http_404_reports_http_error(self) -> None:
        out = self.out_path("missing.bin")
        result = self.run_dl(self.url_for("/status/404"), "-o", str(out))
        doc = self.assert_error(result, 3, {"http_error"})
        self.assertIn("404", doc["error"]["message"])
        self.assertFalse(out.exists())
        self.assertLessEqual(len(self.server.requests_for("/status/404")), 2)

    def test_auth_required_without_token(self) -> None:
        out = self.out_path("auth.bin")
        result = self.run_dl(self.url_for("/auth/%d" % ONE_MIB), "-o", str(out))
        doc = self.assert_error(result, 3, {"http_error"})
        self.assertIn("401", doc["error"]["message"])
        self.assertFalse(out.exists())
        self.assertLessEqual(len(self.server.requests_for("/auth/")), 2, "401 must not be retried")

    def test_probe_429_is_retried(self) -> None:
        size = ONE_MIB
        out = self.out_path("flaky.bin")
        result = self.run_dl(
            self.url_for("/flaky429/%d?fails=2" % size), "-o", str(out)
        )
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["status"], "downloaded")
        retries = [e for e in self.server.requests_for("/flaky429/") if e["status"] == 429]
        self.assertEqual(len(retries), 2)

    def test_sustained_429_probe_fails(self) -> None:
        out = self.out_path("always429.bin")
        result = self.run_dl(
            self.url_for("/flaky429/%d?fails=20" % ONE_MIB), "-o", str(out)
        )
        doc = self.assert_error(result, 3, {"probe_failed"})
        retries = [e for e in self.server.requests_for("/flaky429/") if e["status"] == 429]
        self.assertGreaterEqual(len(retries), 2)
        self.assertLessEqual(len(retries), 3, "probe must retry at most 3 attempts")
        self.assertFalse(out.exists())

    def test_dropped_connection_is_retried(self) -> None:
        size = ONE_MIB
        out = self.out_path("drop.bin")
        self.server.arm_drop(at=64 * 1024)
        result = self.run_dl(
            self.url_for("/drop/%d?at=%d" % (size, 64 * 1024)),
            "-o",
            str(out),
            "-n",
            "1",
        )
        doc = self.assert_downloaded(result, out, size)
        dropped = [e for e in self.server.requests_for("/drop/") if e.get("dropped")]
        self.assertEqual(len(dropped), 1, "exactly one request should be cut off")
        segment_ranges = [
            e["range"]
            for e in self.server.requests_for("/drop/")
            if e["range"] and e["range"] != "bytes=0-0"
        ]
        self.assertTrue(
            any(value.startswith("bytes=65536-") for value in segment_ranges),
            "retry should resume at the dropped offset, saw %r" % segment_ranges,
        )

    def test_429_range_request_is_retried(self) -> None:
        size = 2 * ONE_MIB
        out = self.out_path("range429.bin")
        self.server.arm_range_retry(2, 429)
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "-n", "2"
        )
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["status"], "downloaded")
        retried = [e for e in self.server.requests_for("/file/") if e["status"] == 429]
        self.assertEqual(len(retried), 2)

    def test_503_range_request_is_retried(self) -> None:
        size = ONE_MIB
        out = self.out_path("range503.bin")
        self.server.arm_range_retry(1, 503)
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "-n", "1"
        )
        self.assert_downloaded(result, out, size)
        retried = [e for e in self.server.requests_for("/file/") if e["status"] == 503]
        self.assertEqual(len(retried), 1)


# ---------------------------------------------------------------------------
# Redirects, auth, headers
# ---------------------------------------------------------------------------


class TestRedirectsAndHeaders(DownloaderTestCase):
    def test_cross_host_redirect_strips_credentials(self) -> None:
        if not self.localhost_redirect_available():
            self.skipTest("localhost does not resolve to the test server on this machine")
        size = ONE_MIB
        target = "http://localhost:%d/file/%d" % (self.server.port, size)
        url = self.url_for("/redirect?to=" + urllib.parse.quote(target, safe=""))
        out = self.out_path("cross.bin")
        result = self.run_dl(
            url,
            "-o",
            str(out),
            "-H",
            "Authorization: Bearer SUPERSECRET",
            "-H",
            "Cookie: session=TOPSECRET",
        )
        self.assert_downloaded(result, out, size)
        target_requests = self.server.requests_for("/file/")
        self.assertTrue(target_requests, "redirect target was never requested")
        for entry in target_requests:
            self.assertNotIn(
                "authorization",
                entry["headers"],
                "Authorization must be stripped on cross-host redirect: %r" % entry,
            )
            self.assertNotIn(
                "cookie",
                entry["headers"],
                "Cookie must be stripped on cross-host redirect: %r" % entry,
            )
        source_requests = self.server.requests_for("/redirect")
        self.assertTrue(
            any("authorization" in entry["headers"] for entry in source_requests),
            "custom Authorization header was not sent to the original host",
        )

    def test_auth_token_and_repeatable_headers(self) -> None:
        size = ONE_MIB
        out = self.out_path("authok.bin")
        result = self.run_dl(
            self.url_for("/auth/%d" % size),
            "-o",
            str(out),
            "-H",
            "X-Test-Token: secret-token",
            "-H",
            "X-Extra: 42",
        )
        self.assert_downloaded(result, out, size)
        entries = self.server.requests_for("/auth/")
        self.assertTrue(entries)
        for entry in entries:
            self.assertEqual(entry["headers"].get("x-test-token"), "secret-token")
            self.assertEqual(entry["headers"].get("x-extra"), "42")

    def test_user_agent_and_referer_are_forwarded(self) -> None:
        size = 1024
        out = self.out_path("ua.bin")
        result = self.run_dl(
            self.url_for("/file/%d" % size),
            "-o",
            str(out),
            "--user-agent",
            "MTTestUA/9.9",
            "--referer",
            "https://example.com/from",
        )
        self.assert_downloaded(result, out, size)
        entries = self.server.requests_for("/file/")
        self.assertTrue(entries)
        for entry in entries:
            self.assertEqual(entry["headers"].get("user-agent"), "MTTestUA/9.9")
            self.assertEqual(entry["headers"].get("referer"), "https://example.com/from")

    def test_verbose_output_never_leaks_secret_headers(self) -> None:
        size = ONE_MIB
        out = self.out_path("redact.bin")
        result = self.run_dl(
            self.url_for("/file/%d" % size),
            "-o",
            str(out),
            "-v",
            "-H",
            "Authorization: Bearer SUPERSECRET",
            "-H",
            "Cookie: session=TOPSECRET",
            quiet=False,
        )
        self.assert_downloaded(result, out, size)
        combined = result.stdout + result.stderr
        self.assertNotIn("SUPERSECRET", combined, "secret header value leaked to the output")
        self.assertNotIn("TOPSECRET", combined, "secret cookie value leaked to the output")
        self.assertIn("[mtd:debug]", result.stderr, "-v should emit debug log lines")
        entries = self.server.requests_for("/file/")
        self.assertTrue(any("authorization" in e["headers"] for e in entries))


# ---------------------------------------------------------------------------
# Filenames / encoding
# ---------------------------------------------------------------------------


class TestFilenamesAndEncoding(DownloaderTestCase):
    def test_content_disposition_utf8_filename(self) -> None:
        size = 1024
        dest = self.tmp / "utf8"
        result = self.run_dl(self.url_for("/disposition/%d" % size), "-d", str(dest))
        doc = self.assert_success(result)
        expected_name = "\u62a5\u544a \u6570\u636e.bin"  # "鎶ュ憡 鏁版嵁.bin"
        path = Path(doc["path"])
        self.assertEqual(path.name, expected_name)
        self.assertTrue(path.is_file(), result.failure_message("UTF-8 named file missing"))
        self.assertEqual(path.parent, dest.resolve())
        self.assertEqual(sha256_file(path), sha256_for(size))

    def test_plain_quoted_disposition_filename(self) -> None:
        size = 1024
        dest = self.tmp / "plain"
        url = self.url_for("/disposition/%d?plain=1&name=simple.bin" % size)
        result = self.run_dl(url, "-d", str(dest))
        doc = self.assert_success(result)
        self.assertEqual(Path(doc["path"]).name, "simple.bin")
        self.assertEqual(sha256_file(dest / "simple.bin"), sha256_for(size))

    def test_filename_sanitizing_from_disposition(self) -> None:
        size = 1024
        cases = [
            ("../../evil.bin", "evil.bin"),
            ("..\\..\\evil2.bin", "evil2.bin"),
            ("CON", "_CON"),
            ("NUL.txt", "_NUL.txt"),
            ("a<b>c?d.bin", "a_b_c_d.bin"),
            ("name... ", "name"),
        ]
        for index, (raw_name, expected) in enumerate(cases):
            with self.subTest(requested=raw_name):
                dest = self.tmp / ("case%d" % index)
                url = self.url_for(
                    "/disposition/%d?name=%s"
                    % (size, urllib.parse.quote(raw_name, safe=""))
                )
                result = self.run_dl(url, "-d", str(dest))
                doc = self.assert_success(result)
                files = [item for item in dest.iterdir() if item.is_file()]
                self.assertEqual(len(files), 1, "expected exactly one downloaded file")
                self.assertEqual(files[0].name, expected)
                self.assertFalse(
                    any(char in files[0].name for char in '<>:"/\\|?*'),
                    "invalid Windows filename characters were not replaced",
                )
                self.assertEqual(sha256_file(files[0]), sha256_for(size))
                self.assertEqual(os.path.normcase(doc["path"]), os.path.normcase(str(files[0])))

    def test_long_filename_is_capped(self) -> None:
        size = 1024
        dest = self.tmp / "long"
        raw_name = "x" * 300 + ".bin"
        url = self.url_for(
            "/disposition/%d?name=%s" % (size, urllib.parse.quote(raw_name, safe=""))
        )
        result = self.run_dl(url, "-d", str(dest))
        self.assert_success(result)
        files = [item for item in dest.iterdir() if item.is_file()]
        self.assertEqual(len(files), 1)
        self.assertLessEqual(len(files[0].name), 150, "filename must be capped at 150 chars")

    def test_filename_sanitizer_unit(self) -> None:
        try:
            module = load_downloader_module()
        except Exception as exc:  # pragma: no cover - import failures are reported
            self.skipTest("cannot import scripts/download.py: %s" % exc)
        sanitize = find_callable(
            module, ("_sanitize_filename", "sanitize_filename", "safe_filename")
        )
        if sanitize is None:
            self.skipTest("no exported filename sanitizer function to unit test")
        cases = [
            ("../../evil.bin", "evil.bin"),
            ("CON", "_CON"),
            ("NUL.txt", "_NUL.txt"),
            ("a<b>c?d.bin", "a_b_c_d.bin"),
            ("name... ", "name"),
            ("", "download"),
            (".", "download"),
            ("..", "download"),
        ]
        for raw_name, expected in cases:
            with self.subTest(requested=raw_name):
                self.assertEqual(sanitize(raw_name), expected)
        self.assertLessEqual(len(sanitize("x" * 300 + ".bin")), 150)
        parse = find_callable(module, ("_filename_from_disposition",))
        if parse is not None:
            decoded = parse(
                "attachment; filename=\"fallback.bin\"; "
                "filename*=UTF-8''%E6%8A%A5%E5%91%8A.bin"
            )
            self.assertEqual(decoded, "\u62a5\u544a.bin")

    def test_pyioencoding_cp936_output_is_utf8(self) -> None:
        size = 1024
        dest = self.tmp / "cp936"
        result = self.run_dl(
            self.url_for("/disposition/%d" % size),
            "-d",
            str(dest),
            extra_env={"PYTHONIOENCODING": "cp936"},
        )
        doc = self.assert_success(result)
        path = Path(doc["path"])
        self.assertEqual(path.name, "\u62a5\u544a \u6570\u636e.bin")
        self.assertTrue(path.is_file(), result.failure_message("file missing under cp936 env"))
        self.assertEqual(sha256_file(path), sha256_for(size))


# ---------------------------------------------------------------------------
# Existing files, artifacts, locks, clean / overwrite
# ---------------------------------------------------------------------------


class TestExistingFilesAndArtifacts(DownloaderTestCase):
    def test_already_exists_matching_size(self) -> None:
        size = ONE_MIB
        out = self.out_path("exists.bin")
        out.write_bytes(content_for(size))
        result = self.run_dl(self.url_for("/file/%d" % size), "-o", str(out))
        doc = self.assert_success(result, statuses=("already_exists",))
        self.assertEqual(doc["status"], "already_exists")
        self.assertEqual(doc["bytes"], size)
        self.assertIsNone(doc["sha256"])
        self.assertEqual(doc["connections"], 0)
        self.assertEqual(sha256_file(out), sha256_for(size))
        self.assert_artifacts_cleaned(out)

    def test_already_exists_with_correct_sha256(self) -> None:
        size = ONE_MIB
        out = self.out_path("exists-sha.bin")
        out.write_bytes(content_for(size))
        result = self.run_dl(
            self.url_for("/file/%d" % size),
            "-o",
            str(out),
            "--sha256",
            sha256_for(size),
        )
        doc = self.assert_success(result, statuses=("already_exists",))
        self.assertEqual(doc["sha256"], sha256_for(size))

    def test_already_exists_with_wrong_sha256_exits_4(self) -> None:
        size = ONE_MIB
        out = self.out_path("exists-bad.bin")
        garbage = b"\x00" * size
        out.write_bytes(garbage)
        result = self.run_dl(
            self.url_for("/file/%d" % size),
            "-o",
            str(out),
            "--sha256",
            sha256_for(size),
        )
        doc = self.assert_error(result, 4, {"verification_failed"})
        self.assertIn("overwrite", (doc["error"].get("hint") or "").lower())
        self.assertEqual(out.read_bytes(), garbage, "existing file must not be touched")

    def test_existing_file_with_wrong_size_exits_5(self) -> None:
        size = ONE_MIB
        out = self.out_path("exists-size.bin")
        out.write_bytes(b"tiny")
        result = self.run_dl(self.url_for("/file/%d" % size), "-o", str(out))
        self.assert_error(result, 5, {"target_exists"})
        self.assertEqual(out.read_bytes(), b"tiny")

    def test_overwrite_replaces_existing_and_discards_partial_state(self) -> None:
        size = ONE_MIB
        out = self.out_path("overwrite.bin")
        out.write_bytes(b"stale final content")
        Path(str(out) + ".part").write_bytes(b"stale part")
        state_path = Path(str(out) + ".part.json")
        state_path.write_text(
            json.dumps(
                {
                    "version": 1,
                    "mode": "multi",
                    "url": self.url_for("/file/%d" % size),
                    "path": str(out),
                    "total_size": size,
                    "segments": [{"start": 0, "end": size, "done": 0}],
                }
            ),
            encoding="utf-8",
        )
        Path(str(out) + ".part.lock").write_text(
            json.dumps({"pid": self.dead_pid(), "started": date_string()}),
            encoding="utf-8",
        )
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "--overwrite"
        )
        doc = self.assert_downloaded(result, out, size)
        self.assertEqual(doc["status"], "downloaded")
        self.assert_artifacts_cleaned(out)

    def test_overwrite_refuses_live_lock_and_keeps_existing_files(self) -> None:
        size = 1024
        out = self.out_path("overwrite-live.bin")
        out.write_bytes(b"keep me")
        lock_path = Path(str(out) + ".part.lock")
        lock_path.write_text(
            json.dumps({"pid": os.getpid(), "started": date_string()}), encoding="utf-8"
        )
        part = Path(str(out) + ".part")
        part.write_bytes(b"partial owned by the live process")
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "--overwrite"
        )
        self.assert_error(result, 6, {"locked"})
        self.assertEqual(out.read_bytes(), b"keep me", "--overwrite must not clobber a live download")
        self.assertTrue(part.exists(), "--overwrite must not delete artifacts under a live lock")
        self.assertTrue(lock_path.exists(), "--overwrite must not delete a live lock")

    def test_clean_removes_artifacts_but_keeps_final_file(self) -> None:
        size = 1024
        out = self.out_path("clean.bin")
        out.write_bytes(content_for(size))
        dead_pid = self.dead_pid()
        artifacts = [
            Path(str(out) + ".part"),
            Path(str(out) + ".part.json"),
            Path(str(out) + ".part.json.tmp"),
        ]
        for path in artifacts:
            path.write_bytes(b"{}")
        lock_path = Path(str(out) + ".part.lock")
        lock_path.write_text(
            json.dumps({"pid": dead_pid, "started": date_string()}), encoding="utf-8"
        )
        result = self.run_dl(self.url_for("/file/%d" % size), "--clean", "-o", str(out))
        doc = self.assert_success(result, statuses=("cleaned",))
        self.assertEqual(doc["status"], "cleaned")
        removed = doc.get("removed")
        self.assertIsInstance(removed, list)
        self.assertEqual(len(removed), 4, "part, state, tmp state and dead lock should be removed")
        for path in artifacts + [lock_path]:
            self.assertFalse(path.exists(), "%s was not removed" % path)
        self.assertTrue(out.is_file(), "--clean must not remove the final file")
        self.assertEqual(out.read_bytes(), content_for(size))

    def test_clean_with_nothing_to_do(self) -> None:
        out = self.out_path("nothing.bin")
        result = self.run_dl(self.url_for("/file/1024"), "--clean", "-o", str(out))
        doc = self.assert_success(result, statuses=("cleaned",))
        self.assertEqual(doc["removed"], [])
        self.assertFalse(out.exists())

    def test_clean_runs_without_network(self) -> None:
        out = self.out_path("cleanonline.bin")
        part = Path(str(out) + ".part")
        part.write_bytes(b"stale bytes")
        sock = socket.socket()
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        sock.close()
        url = "http://127.0.0.1:%d/file/1024" % port
        result = self.run_dl(url, "--clean", "-o", str(out))
        doc = self.assert_success(result, statuses=("cleaned",))
        self.assertFalse(part.exists(), "--clean must work without any network access")
        self.assertEqual(
            [os.path.normcase(path) for path in doc["removed"]],
            [os.path.normcase(str(part))],
        )

    def test_clean_refuses_live_lock(self) -> None:
        out = self.out_path("cleanlive.bin")
        part = Path(str(out) + ".part")
        part.write_bytes(b"partial")
        lock_path = Path(str(out) + ".part.lock")
        lock_path.write_text(
            json.dumps({"pid": os.getpid(), "started": date_string()}), encoding="utf-8"
        )
        result = self.run_dl(self.url_for("/file/1024"), "--clean", "-o", str(out))
        self.assert_error(result, 6, {"locked"})
        self.assertTrue(part.exists(), "artifacts must be kept while a live lock exists")
        self.assertTrue(lock_path.exists())

    def test_live_lock_blocks_download(self) -> None:
        out = self.out_path("live.bin")
        lock_path = Path(str(out) + ".part.lock")
        lock_path.write_text(
            json.dumps({"pid": os.getpid(), "started": date_string()}), encoding="utf-8"
        )
        result = self.run_dl(self.url_for("/file/1024"), "-o", str(out))
        self.assert_error(result, 6, {"locked"})
        self.assertFalse(out.exists())

    def test_dead_lock_is_reclaimed(self) -> None:
        size = 1024
        out = self.out_path("dead.bin")
        lock_path = Path(str(out) + ".part.lock")
        lock_path.write_text(
            json.dumps({"pid": self.dead_pid(), "started": date_string()}),
            encoding="utf-8",
        )
        result = self.run_dl(self.url_for("/file/%d" % size), "-o", str(out))
        self.assert_downloaded(result, out, size)
        self.assertFalse(lock_path.exists())

    def test_wrong_sha256_keeps_partial_state_and_no_final_file(self) -> None:
        size = ONE_MIB
        out = self.out_path("verify.bin")
        wrong = "0" * 64
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "--sha256", wrong
        )
        doc = self.assert_error(result, 4, {"verification_failed"})
        self.assertFalse(out.exists(), "final file must not appear on hash mismatch")
        part = Path(str(out) + ".part")
        state_path = Path(str(out) + ".part.json")
        self.assertTrue(part.is_file(), "partial file must be kept for diagnosis")
        self.assertTrue(state_path.is_file(), "state file must be kept for diagnosis")
        state = read_json_file(state_path)
        self.assertIsInstance(state, dict)
        self.assertIs(state.get("verification_failed"), True)
        self.assertEqual(part.stat().st_size, size)

        # A rerun with the correct digest recovers the finished partial file.
        recovered = self.run_dl(
            self.url_for("/file/%d" % size),
            "-o",
            str(out),
            "--sha256",
            sha256_for(size),
        )
        doc2 = self.assert_downloaded(recovered, out, size, statuses=("downloaded", "resumed"))
        self.assertEqual(doc2["sha256"], sha256_for(size))
        self.assert_artifacts_cleaned(out)


# ---------------------------------------------------------------------------
# Resume / interruption / identity changes
# ---------------------------------------------------------------------------


class TestResumeAndInterruption(DownloaderTestCase):
    def test_kill_then_immediate_rerun_resumes(self) -> None:
        size = 4 * ONE_MIB
        bps = 1536 * 1024  # 1.5 MiB/s: ~2.7s total, interrupted near 25%
        out = self.out_path("killed.bin")
        url = self.url_for("/rate/%d?bps=%d" % (size, bps))
        proc, argv = self.start_download(url, "-o", str(out))
        state_path = Path(str(out) + ".part.json")
        observed_done, _ = self.wait_for_progress(proc, state_path, size, 0.25)
        self.kill_and_verify(proc, argv)

        state = read_json_file(state_path)
        self.assertIsInstance(state, dict, "interrupted download must leave a valid .part.json")
        done_total = self.assert_multi_state_shape(state, size)
        self.assertGreaterEqual(done_total, observed_done)
        self.assertLess(done_total, size, "the kill must happen before completion")
        self.assertEqual(state["url"], url)
        self.assertEqual(state["final_url"], url)
        self.assertEqual(os.path.normcase(state["path"]), os.path.normcase(str(out)))
        self.assertEqual(state["etag"], '"rate-%d"' % size)
        self.assertIs(state.get("verification_failed", False), False)

        # The partial file is preallocated to total_size; verify every claimed
        # byte was really written (done must never run ahead of the OS write).
        part = Path(str(out) + ".part")
        self.assertTrue(part.is_file())
        self.assertEqual(part.stat().st_size, size, "multi mode preallocates .part")
        expected = content_for(size)
        with open(part, "rb") as handle:
            for segment in state["segments"]:
                if not segment["done"]:
                    continue
                handle.seek(segment["start"])
                actual = handle.read(segment["done"])
                self.assertEqual(
                    actual,
                    expected[segment["start"]: segment["start"] + segment["done"]],
                    "state claims bytes %d..%d that were not written"
                    % (segment["start"], segment["start"] + segment["done"]),
                )

        # The lock file is left behind with the dead PID of the killed process.
        lock_path = Path(str(out) + ".part.lock")
        self.assertTrue(lock_path.is_file(), "kill must leave the lock for automatic reclaim")
        lock = read_json_file(lock_path)
        self.assertIsInstance(lock, dict)
        self.assertEqual(lock["pid"], proc.pid)

        # Immediate rerun (no cleanup) must reclaim the dead lock and resume.
        result = self.run_dl(url, "-o", str(out))
        doc = self.assert_downloaded(result, out, size, statuses=("resumed",))
        self.assertEqual(doc["status"], "resumed")
        self.assertIs(doc["restarted"], False)
        self.assertEqual(doc["resumed_from_bytes"], done_total)
        self.assertEqual(doc["sha256"], sha256_for(size))
        self.assert_artifacts_cleaned(out)

    def test_etag_change_restarts_from_scratch(self) -> None:
        size = 2 * ONE_MIB
        bps = ONE_MIB
        out = self.out_path("etag.bin")
        url = self.url_for("/etag/%d?bps=%d" % (size, bps))
        proc, argv = self.start_download(url, "-o", str(out))
        state_path = Path(str(out) + ".part.json")
        self.wait_for_progress(proc, state_path, size, 0.25)
        self.kill_and_verify(proc, argv)
        state = read_json_file(state_path)
        self.assertIsInstance(state, dict)
        self.assertEqual(state["etag"], '"etag-gen-1"')

        self.server.flip_etag()
        result = self.run_dl(url, "-o", str(out))
        doc = self.assert_downloaded(result, out, size, statuses=("downloaded",))
        self.assertEqual(doc["status"], "downloaded")
        self.assertIs(doc["restarted"], True, "ETag change must restart, not resume")
        self.assertEqual(doc["resumed_from_bytes"], 0)
        self.assertEqual(doc["sha256"], sha256_for(size))
        segment_ranges = [
            entry["range"]
            for entry in self.server.requests_for("/etag/")
            if entry["range"] and entry["range"] != "bytes=0-0"
        ]
        self.assertTrue(
            any(value.startswith("bytes=0-") for value in segment_ranges),
            "restart must re-download from byte 0, saw %r" % segment_ranges,
        )
        self.assert_artifacts_cleaned(out)

    def test_range_lost_preserves_state_then_single_stream_restart(self) -> None:
        size = 4 * ONE_MIB
        out = self.out_path("rangelost.bin")
        url = self.url_for("/rangelost/%d" % size)
        self.server.arm_rangelost(after=3)
        result = self.run_dl(url, "-o", str(out), "-n", "4")
        doc = self.assert_error(result, 3, {"range_lost"})
        self.assertFalse(out.exists(), "aborted download must not leave a final file")
        part = Path(str(out) + ".part")
        state_path = Path(str(out) + ".part.json")
        self.assertTrue(part.is_file(), "range_lost must preserve the partial file")
        state = read_json_file(state_path)
        self.assertIsInstance(state, dict, "range_lost must preserve the state file")
        self.assert_multi_state_shape(state, size)

        # The next run sees a 200 reply for its range probe and falls back to a
        # single-stream restart (the server is still answering 200).
        recovery = self.run_dl(url, "-o", str(out))
        doc2 = self.assert_downloaded(recovery, out, size, statuses=("downloaded", "resumed"))
        self.assertEqual(doc2["sha256"], sha256_for(size))
        self.assert_artifacts_cleaned(out)


# ---------------------------------------------------------------------------
# Adaptive splitting (IDM-style, CONTRACT invariant 11)
# ---------------------------------------------------------------------------


class TestAdaptiveSplitting(DownloaderTestCase):
    """Coverage for ``--adaptive`` v1.2.0 (rate-based split, ramp, rebalance, congestion)."""

    #: CONTRACT invariant 11: a split requires >= 2 * 512 KiB remaining, so no
    #: segment smaller than 512 KiB may ever appear.
    ADAPTIVE_MIN_SPLIT = 512 * 1024
    #: CONTRACT invariant 11: persisted segment bound is min(4096, max(16, 8*n)).
    ADAPTIVE_MAX_SEGMENTS = 4096
    ADAPTIVE_MAX_SEGMENT_FACTOR = 8

    # -- helpers -----------------------------------------------------------

    def _segment_limit(self, effective: int) -> int:
        return min(
            self.ADAPTIVE_MAX_SEGMENTS,
            max(16, effective * self.ADAPTIVE_MAX_SEGMENT_FACTOR),
        )

    def _collect_snapshots(
        self,
        proc,
        state_path: Path,
        total: int | None = None,
        stop_at: float = 0.7,
    ) -> list:
        """Poll ``.part.json`` while *proc* runs and return distinct snapshots.

        Polling stops once *stop_at* of *total* bytes are reported (well before
        the process exits) so the test never holds the state file open while
        the downloader deletes it during finalize -- on Windows that sharing
        violation would make the deletion silently fail.
        """
        snapshots = []
        last_key = None
        while proc.poll() is None:
            state = read_json_file(state_path)
            if isinstance(state, dict):
                segments = state.get("segments") or []
                key = tuple(
                    (segment.get("start"), segment.get("end"), segment.get("done"))
                    for segment in segments
                )
                if key and key != last_key:
                    snapshots.append([dict(segment) for segment in segments])
                    last_key = key
                if total is not None:
                    done = sum(int(segment.get("done", 0)) for segment in segments)
                    if done >= int(total * stop_at):
                        break
            time.sleep(0.01)
        return snapshots

    # -- tests -------------------------------------------------------------

    def test_adaptive_grows_segments_and_downloads_correctly(self) -> None:
        size = 8 * ONE_MIB
        bps = 2 * ONE_MIB  # ~4s: long enough for several monitor splits
        capacity = 8
        effective = min(capacity, size // ONE_MIB)
        initial = max(1, effective // 2)
        segment_limit = self._segment_limit(effective)
        out = self.out_path("adaptive.bin")
        url = self.url_for("/rate/%d?bps=%d" % (size, bps))
        proc, argv = self.start_download(
            url, "-o", str(out), "-n", str(capacity), "--adaptive"
        )
        snapshots = self._collect_snapshots(
            proc, Path(str(out) + ".part.json"), total=size
        )
        result = self.finish_process(proc, argv, timeout=120)
        doc = self.assert_downloaded(result, out, size, statuses=("downloaded",))
        self.assertEqual(doc["connections"], effective)
        self.assert_artifacts_cleaned(out)
        self.assertEqual(self.server.errors, [], "test server recorded unexpected handler errors")

        self.assertTrue(snapshots, "no .part.json snapshots were captured during the run")
        counts = [len(snapshot) for snapshot in snapshots]
        self.assertEqual(
            counts[0], initial, "adaptive must start with max(1, n//2) segments: %r" % counts
        )
        self.assertGreater(max(counts), initial, "adaptive never split a segment: %r" % counts)
        self.assertLessEqual(
            max(counts),
            segment_limit,
            "persisted segments exceeded the v1.2 rebalancing bound: %r" % counts,
        )
        for snapshot in snapshots:
            self.assert_contiguous_partition(
                snapshot,
                size,
                max_segments=segment_limit,
                min_segment_length=self.ADAPTIVE_MIN_SPLIT,
                context="during adaptive transfer (counts=%r)" % counts,
            )

        # The contract bounds CONCURRENT workers by -n (persisted segments may
        # exceed it through late-phase rebalancing).
        active, max_concurrency = self.server.data_concurrency()
        self.assertEqual(active, 0, "server still saw body requests in flight after exit")
        self.assertLessEqual(
            max_concurrency, capacity, "concurrent workers exceeded the -n cap"
        )
        self.assertGreaterEqual(
            max_concurrency, initial + 1, "adaptive did not add a worker beyond the initial set"
        )

        segment_requests = [
            entry
            for entry in self.server.requests_for("/rate/")
            if entry["range"] and entry["range"] != "bytes=0-0"
        ]
        self.assertGreater(
            len(segment_requests), initial, "splits must create additional range requests"
        )

    def test_adaptive_kill_after_split_then_resume(self) -> None:
        size = 4 * ONE_MIB
        bps = 1536 * 1024  # ~2.7s total; split happens around 0.5-1.0s
        capacity = 8
        # connections are clamped to total // min_chunk_size (default 1 MiB)
        effective = min(capacity, size // ONE_MIB)
        initial = max(1, effective // 2)
        out = self.out_path("adaptive-kill.bin")
        url = self.url_for("/rate/%d?bps=%d" % (size, bps))
        proc, argv = self.start_download(
            url, "-o", str(out), "-n", str(capacity), "--adaptive"
        )
        state_path = Path(str(out) + ".part.json")
        deadline = time.monotonic() + 30.0
        observed_done = 0
        observed_segments = 0
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                self.fail("download finished before it could be interrupted after a split")
            state = read_json_file(state_path)
            if isinstance(state, dict):
                segments = state.get("segments") or []
                done = sum(int(segment.get("done", 0)) for segment in segments)
                observed_done = max(observed_done, done)
                observed_segments = max(observed_segments, len(segments))
                if len(segments) > initial and done >= int(size * 0.2):
                    break
            time.sleep(0.01)
        self.assertGreater(
            observed_segments,
            initial,
            "no adaptive split was observed before the kill (segments=%d)" % observed_segments,
        )
        self.kill_and_verify(proc, argv)
        self.assertTrue(
            self.server.wait_for(
                lambda: self.server.data_concurrency()[0] == 0, timeout=10.0
            ),
            "server worker requests did not drain after the kill",
        )
        active, max_concurrency = self.server.data_concurrency()
        self.assertEqual(active, 0)
        self.assertLessEqual(
            max_concurrency, effective, "concurrent workers exceeded the -n cap"
        )

        state = read_json_file(state_path)
        self.assertIsInstance(state, dict, "interrupted adaptive download must keep a state file")
        done_total = self.assert_multi_state_shape(
            state,
            size,
            max_segments=self._segment_limit(effective),
            min_segment_length=self.ADAPTIVE_MIN_SPLIT,
        )
        segment_count = len(state["segments"])
        self.assertGreaterEqual(
            segment_count, initial + 1, "the killed layout must contain a split segment"
        )
        self.assertGreaterEqual(done_total, observed_done)
        self.assertLess(done_total, size, "the kill must happen before completion")

        # The killed process leaves the lock behind for automatic dead-PID reclaim.
        lock_path = Path(str(out) + ".part.lock")
        self.assertTrue(lock_path.is_file(), "kill must leave the lock for automatic reclaim")
        lock = read_json_file(lock_path)
        self.assertIsInstance(lock, dict)
        self.assertEqual(lock["pid"], proc.pid)

        # Immediate rerun with a SMALLER -n than the stored segment count: the
        # saved adaptive split layout must be reused (additive: -n may not
        # invalidate stored segments), not silently restarted.
        result = self.run_dl(url, "-o", str(out), "-n", "2")
        doc = self.assert_downloaded(result, out, size, statuses=("resumed",))
        self.assertEqual(doc["status"], "resumed")
        self.assertIs(doc["restarted"], False)
        self.assertEqual(doc["resumed_from_bytes"], done_total)
        self.assertEqual(doc["sha256"], sha256_for(size))
        self.assert_artifacts_cleaned(out)

        expected_offsets = {
            segment["start"] + segment["done"]
            for segment in state["segments"]
            if 0 < segment["done"] < segment["end"] - segment["start"]
        }
        self.assertTrue(
            expected_offsets, "at least one stored segment should be partially done"
        )
        request_starts = set()
        for entry in self.server.requests_for("/rate/"):
            match = re.match(r"bytes=(\d+)-", entry["range"] or "")
            if match:
                request_starts.add(int(match.group(1)))
        self.assertTrue(
            expected_offsets.issubset(request_starts),
            "resume did not continue from the stored split offsets: expected %r in %r"
            % (expected_offsets, sorted(request_starts)),
        )

    def test_adaptive_late_rebalancing_on_uneven_server(self) -> None:
        """Rate-based targeting keeps splitting the slow range; persisted segments
        may exceed the worker cap while concurrent workers stay within -n."""
        size = 16 * ONE_MIB
        capacity = 4
        effective = min(capacity, size // ONE_MIB)
        initial = max(1, effective // 2)
        segment_limit = self._segment_limit(effective)
        fast_bps = 32 * ONE_MIB
        slow_bps = 4 * ONE_MIB
        out = self.out_path("adaptive-uneven.bin")
        url = self.url_for(
            "/uneven/%d?bps=%d&slow_start=0&slow_bps=%d" % (size, fast_bps, slow_bps)
        )
        proc, argv = self.start_download(
            url, "-o", str(out), "-n", str(capacity), "--adaptive"
        )
        snapshots = self._collect_snapshots(
            proc, Path(str(out) + ".part.json"), total=size, stop_at=0.85
        )
        result = self.finish_process(proc, argv, timeout=120)
        doc = self.assert_downloaded(result, out, size, statuses=("downloaded",))
        self.assertEqual(doc["connections"], effective)
        self.assert_artifacts_cleaned(out)

        self.assertTrue(snapshots, "no state snapshots captured")
        counts = [len(snapshot) for snapshot in snapshots]
        self.assertEqual(counts[0], initial)
        self.assertGreater(
            max(counts),
            capacity,
            "late-phase rebalancing never pushed persisted segments above the cap: %r" % counts,
        )
        self.assertLessEqual(max(counts), segment_limit)
        for snapshot in snapshots:
            self.assert_contiguous_partition(
                snapshot,
                size,
                max_segments=segment_limit,
                min_segment_length=self.ADAPTIVE_MIN_SPLIT,
                context="during uneven adaptive transfer (counts=%r)" % counts,
            )
        active, max_concurrency = self.server.data_concurrency()
        self.assertEqual(active, 0)
        self.assertLessEqual(
            max_concurrency, capacity, "concurrent workers exceeded the -n cap"
        )
        self.assertGreaterEqual(max_concurrency, 2, "adaptive never used the available workers")

        # The very first segment is the one served at slow_bps; rate-based
        # targeting must split it (its end shrinks across checkpoints).
        first_segment_ends = {snapshot[0]["end"] for snapshot in snapshots if snapshot}
        self.assertGreaterEqual(
            len(first_segment_ends),
            2,
            "the slow segment was never split; ends seen: %r" % first_segment_ends,
        )

    def test_adaptive_fast_ramp_reaches_cap_quickly(self) -> None:
        size = 32 * ONE_MIB
        capacity = 8
        bps = 32 * ONE_MIB  # ~1s transfer: drives the fast burst ramp path
        out = self.out_path("adaptive-fast.bin")
        url = self.url_for("/rate/%d?bps=%d" % (size, bps))
        proc, argv = self.start_download(
            url, "-o", str(out), "-n", str(capacity), "--adaptive"
        )
        snapshots = self._collect_snapshots(
            proc, Path(str(out) + ".part.json"), total=size, stop_at=0.85
        )
        result = self.finish_process(proc, argv, timeout=120)
        doc = self.assert_downloaded(result, out, size, statuses=("downloaded",))
        self.assertEqual(doc["connections"], capacity)
        self.assert_artifacts_cleaned(out)

        active, max_concurrency = self.server.data_concurrency()
        self.assertEqual(active, 0)
        self.assertLessEqual(
            max_concurrency, capacity, "concurrent workers exceeded the -n cap"
        )
        self.assertGreaterEqual(
            max_concurrency,
            capacity - 2,
            "fast ramp did not reach near the -n cap (max concurrency %d)" % max_concurrency,
        )
        if snapshots:
            self.assertGreater(
                max(len(snapshot) for snapshot in snapshots),
                max(1, capacity // 2),
                "fast ramp did not add segments before the transfer finished",
            )

    def test_adaptive_congestion_backoff_logs_and_completes(self) -> None:
        size = 2 * ONE_MIB
        capacity = 2
        effective = min(capacity, size // ONE_MIB)
        for status in (429, 503):
            with self.subTest(retry_status=status):
                self.server.reset()
                out = self.out_path("adaptive-congestion-%d.bin" % status)
                self.server.arm_range_retry(3, status)
                result = self.run_dl(
                    self.url_for("/file/%d" % size),
                    "-o",
                    str(out),
                    "-n",
                    str(capacity),
                    "--adaptive",
                    quiet=False,
                )
                doc = self.assert_downloaded(result, out, size, statuses=("downloaded",))
                self.assertEqual(doc["connections"], effective)
                self.assertIn(
                    "congestion detected",
                    result.stderr,
                    result.failure_message("missing informational congestion log"),
                )
                reduced = re.findall(
                    r"lowering adaptive connection cap to (\d+)", result.stderr
                )
                self.assertTrue(
                    reduced,
                    "congestion log did not name the lowered connection cap: %r"
                    % result.stderr[-500:],
                )
                self.assertLess(int(reduced[0]), effective)
                self.assertNotIn("Traceback", result.stderr)

    def test_adaptive_with_single_connection_stays_one_segment(self) -> None:
        size = 2 * ONE_MIB
        bps = ONE_MIB
        out = self.out_path("adaptive-n1.bin")
        url = self.url_for("/rate/%d?bps=%d" % (size, bps))
        proc, argv = self.start_download(
            url, "-o", str(out), "-n", "1", "--adaptive"
        )
        state_path = Path(str(out) + ".part.json")
        snapshots = self._collect_snapshots(proc, state_path, total=size, stop_at=0.5)
        result = self.finish_process(proc, argv, timeout=120)
        doc = self.assert_downloaded(result, out, size, statuses=("downloaded",))
        self.assertEqual(doc["connections"], 1)
        self.assert_artifacts_cleaned(out)
        active, max_concurrency = self.server.data_concurrency()
        self.assertEqual(active, 0)
        self.assertLessEqual(max_concurrency, 1, "--adaptive -n 1 must stay single-worker")
        self.assertTrue(snapshots, "no state snapshots captured")
        self.assertGreaterEqual(
            len(snapshots), 2, "expected at least two checkpoints of a growing single segment"
        )
        for snapshot in snapshots:
            self.assert_contiguous_partition(
                snapshot,
                size,
                max_segments=1,
                context="with --adaptive -n 1",
            )
            self.assertEqual(len(snapshot), 1)

    def test_adaptive_does_not_change_single_stream_paths(self) -> None:
        size = 2 * ONE_MIB
        cases = [
            ("norange", self.url_for("/norange/%d" % size), size, ()),
            ("chunked", self.url_for("/chunked/%d" % ONE_MIB), ONE_MIB, ()),
            (
                "no-range-flag",
                self.url_for("/file/%d" % size),
                size,
                ("--no-range",),
            ),
        ]
        for name, url, expected_size, extra_args in cases:
            with self.subTest(case=name):
                out = self.out_path("adaptive-%s.bin" % name)
                result = self.run_dl(
                    url,
                    "-o",
                    str(out),
                    "-n",
                    "8",
                    "--adaptive",
                    *extra_args,
                )
                doc = self.assert_downloaded(result, out, expected_size)
                self.assertEqual(doc["status"], "downloaded")
                self.assertEqual(
                    doc["connections"], 1, "single-stream paths must ignore --adaptive"
                )
                self.assert_artifacts_cleaned(out)

    def test_adaptive_dry_run_reports_initial_segments_and_cap(self) -> None:
        size = 10 * ONE_MIB
        cases = [(8, 4), (6, 3)]
        for capacity, expected_segments in cases:
            with self.subTest(connections=capacity):
                target_dir = self.tmp / ("adaptive-plan-%d" % capacity)
                result = self.run_dl(
                    self.url_for("/file/%d" % size),
                    "-d",
                    str(target_dir),
                    "--dry-run",
                    "-n",
                    str(capacity),
                    "--adaptive",
                )
                doc = self.assert_success(result, statuses=("dry_run",))
                plan = doc["plan"]
                self.assertEqual(
                    plan["segments"],
                    max(1, capacity // 2),
                    "--dry-run must report the initial adaptive segment count",
                )
                self.assertEqual(plan["segments"], expected_segments)
                self.assertEqual(
                    doc["connections"], capacity, "--dry-run must report the -n cap"
                )
                self.assertEqual(plan["total_bytes"], size)
                self.assertIs(plan["range_supported"], True)
                self.assertFalse(target_dir.exists(), "--dry-run must not create the directory")

    def test_adaptive_flag_is_in_help(self) -> None:
        result = self.run_raw([sys.executable, "-S", str(DOWNLOAD_PY), "--help"])
        self.assertEqual(result.returncode, 0, result.failure_message("--help failed"))
        self.assertIn("--adaptive", result.stdout)


# ---------------------------------------------------------------------------
# Bandwidth limit (CONTRACT invariant 13)
# ---------------------------------------------------------------------------


class TestLimitRate(DownloaderTestCase):
    def test_limit_rate_single_file_is_slower_and_correct(self) -> None:
        size = 2 * ONE_MIB
        out = self.out_path("limited.bin")
        result = self.run_dl(
            self.url_for("/file/%d" % size), "-o", str(out), "--limit-rate", "512K"
        )
        self.assert_downloaded(result, out, size)
        self.assertGreaterEqual(
            result.elapsed,
            2.5,
            "2 MiB at --limit-rate 512K took only %.2fs (burst allowance is ~1s)"
            % result.elapsed,
        )
        self.assertLess(result.elapsed, 30.0, "rate limiter is far slower than configured")

    def test_limit_rate_shared_across_batch(self) -> None:
        # Three distinct 1 MiB files.  A process-wide bucket must spend
        # ~(3 MiB - burst) / 512 KiB/s ≈ 5 s; per-file buckets would take ~3 s.
        sizes = [ONE_MIB, ONE_MIB + 1, ONE_MIB + 2]
        urls = [self.url_for("/file/%d" % size) for size in sizes]
        dest = self.tmp / "limited-batch"
        result = self.run_urls(
            urls, "-d", str(dest), "--limit-rate", "512K", timeout=180
        )
        doc = self.assert_batch_envelope(result, 0)
        self.assertIs(doc["ok"], True)
        self.assertEqual(doc["succeeded"], 3)
        self.assertGreaterEqual(
            result.elapsed,
            4.2,
            "batch did not share one --limit-rate bucket (took %.2fs)" % result.elapsed,
        )
        for size, file_doc in zip(sizes, doc["files"]):
            path = Path(file_doc["path"])
            self.assertTrue(path.is_file())
            self.assertEqual(sha256_file(path), sha256_for(size))

    def test_limit_rate_applies_to_single_stream(self) -> None:
        # Invariant 13: the bucket is shared by segment *and* single-stream
        # workers; a chunked/no-Range fallback must be throttled too.
        size = 2 * ONE_MIB
        out = self.out_path("limited-single.bin")
        result = self.run_dl(
            self.url_for("/chunked/%d" % size),
            "-o",
            str(out),
            "--limit-rate",
            "512K",
            "--no-range",
        )
        self.assert_downloaded(result, out, size)
        self.assertGreaterEqual(
            result.elapsed,
            2.5,
            "single-stream download was not throttled (%.2fs)" % result.elapsed,
        )

    def test_limit_rate_parsing(self) -> None:
        out = self.out_path("zero.bin")
        result = self.run_dl(
            self.url_for("/file/1024"), "-o", str(out), "--limit-rate", "0"
        )
        self.assert_downloaded(result, out, 1024)
        self.assertLess(result.elapsed, 10.0)

        out2 = self.out_path("two-m.bin")
        result2 = self.run_dl(
            self.url_for("/file/1024"), "-o", str(out2), "--limit-rate", "2M"
        )
        self.assert_downloaded(result2, out2, 1024)

        bad = self.run_dl(self.url_for("/file/1024"), "--limit-rate", "banana")
        self.assertEqual(bad.returncode, 2, bad.failure_message("invalid rate must be usage error"))
        self.assertIn("invalid size", bad.stderr.lower())
        self.assertEqual(bad.stdout.strip(), "", "argparse rate errors must not emit JSON")


# ---------------------------------------------------------------------------
# Batch queue (CONTRACT invariant 14)
# ---------------------------------------------------------------------------


class TestBatchQueue(DownloaderTestCase):
    def test_batch_two_urls_envelope_and_files(self) -> None:
        sizes = [ONE_MIB, 1000]
        urls = [self.url_for("/file/%d" % size) for size in sizes]
        dest = self.tmp / "batch"
        result = self.run_urls(urls, "-d", str(dest))
        doc = self.assert_batch_envelope(result, 0)
        self.assertIs(doc["ok"], True)
        self.assertEqual((doc["urls"], doc["succeeded"], doc["failed"], doc["skipped"]),
                         (2, 2, 0, 0))
        for size, file_doc in zip(sizes, doc["files"]):
            self.assertEqual(file_doc["status"], "downloaded")
            path = Path(file_doc["path"])
            self.assertTrue(path.is_file(), result.failure_message("missing %s" % path))
            self.assertEqual(path.parent, dest.resolve())
            self.assertEqual(sha256_file(path), sha256_for(size))
            self.assert_artifacts_cleaned(path)

    def test_batch_continues_after_failure_and_exits_with_failure_code(self) -> None:
        good = self.url_for("/file/1000")
        bad = self.url_for("/status/404")
        dest = self.tmp / "mixed"
        result = self.run_urls([bad, good], "-d", str(dest))
        doc = self.assert_batch_envelope(result, 3)
        self.assertIs(doc["ok"], False)
        self.assertEqual((doc["urls"], doc["succeeded"], doc["failed"], doc["skipped"]),
                         (2, 1, 1, 0))
        first, second = doc["files"]
        self.assertIs(first["ok"], False)
        self.assertEqual(first["error"]["code"], "http_error")
        self.assertIs(second["ok"], True)
        self.assertTrue((dest / "1000").is_file())
        self.assertIn("ERROR", result.stderr)

    def test_batch_fail_fast_marks_rest_skipped(self) -> None:
        good = self.url_for("/file/1000")
        bad = self.url_for("/status/404")
        dest = self.tmp / "failfast"
        result = self.run_urls([bad, good, good], "--fail-fast", "-d", str(dest))
        doc = self.assert_batch_envelope(result, 3)
        self.assertEqual((doc["urls"], doc["succeeded"], doc["failed"], doc["skipped"]),
                         (3, 0, 1, 2))
        self.assertEqual(len(doc["files"]), 1)
        self.assertFalse((dest / "1000").exists())

        # A failure after a success also stops the queue, keeping the success.
        dest2 = self.tmp / "failfast2"
        result2 = self.run_urls([good, bad, good], "--fail-fast", "-d", str(dest2))
        doc2 = self.assert_batch_envelope(result2, 3)
        self.assertEqual((doc2["succeeded"], doc2["failed"], doc2["skipped"]), (1, 1, 1))
        self.assertTrue((dest2 / "1000").is_file())

    def test_urls_file_with_comments_and_combined_positional(self) -> None:
        url_a = self.url_for("/file/1000")
        url_b = self.url_for("/file/1024")
        urls_file = self.tmp / "urls.txt"
        urls_file.write_text(
            "# comment line\n\n%s\n   # another comment\n%s\n" % (url_a, url_b),
            encoding="utf-8",
        )
        dest = self.tmp / "urlsfile"
        result = self.run_urls([], "--urls-file", str(urls_file), "-d", str(dest))
        doc = self.assert_batch_envelope(result, 0)
        self.assertEqual((doc["urls"], doc["succeeded"]), (2, 2))
        self.assertTrue((dest / "1000").is_file())
        self.assertTrue((dest / "1024").is_file())

        combined = self.tmp / "combined-urls.txt"
        combined.write_text("# only b\n%s\n" % url_b, encoding="utf-8")
        dest2 = self.tmp / "urlsfile2"
        result2 = self.run_urls([url_a], "--urls-file", str(combined), "-d", str(dest2))
        doc2 = self.assert_batch_envelope(result2, 0)
        self.assertEqual(doc2["urls"], 2)
        self.assertTrue((dest2 / "1000").is_file())
        self.assertTrue((dest2 / "1024").is_file())

    def test_batch_dry_run_creates_nothing(self) -> None:
        urls = [self.url_for("/file/%d" % ONE_MIB), self.url_for("/file/1024")]
        dest = self.tmp / "batch-planned"
        before = set(self.tmp.iterdir())
        result = self.run_urls(urls, "-d", str(dest), "--dry-run")
        doc = self.assert_batch_envelope(result, 0)
        self.assertIs(doc["ok"], True)
        self.assertEqual(doc["succeeded"], 2)
        for file_doc in doc["files"]:
            self.assertEqual(file_doc["status"], "dry_run")
            plan = file_doc["plan"]
            for key in ("filename", "path", "segments", "total_bytes", "range_supported"):
                self.assertIn(key, plan)
        self.assertFalse(dest.exists(), "batch --dry-run must not create the destination")
        self.assertEqual(set(self.tmp.iterdir()), before)

    def test_output_or_clean_with_multiple_urls_is_usage_error(self) -> None:
        urls = [self.url_for("/file/1000"), self.url_for("/file/1024")]
        result = self.run_urls(urls, "-o", str(self.tmp / "x.bin"))
        doc = self.assert_error(result, 2, {"usage"})
        self.assertIn("-o", doc["error"]["message"])
        result2 = self.run_urls(urls, "--clean")
        doc2 = self.assert_error(result2, 2, {"usage"})
        self.assertIn("--clean", doc2["error"]["message"])

        # The same -o invocation is still valid for a single URL.
        out = self.tmp / "single-out.bin"
        single = self.run_urls([urls[0]], "-o", str(out))
        self.assert_downloaded(single, out, 1000)

    def test_batch_rerun_resumes_partial_state(self) -> None:
        size = 2 * ONE_MIB
        url1 = self.url_for("/file/%d" % size)
        url2 = self.url_for("/file/1024")
        dest = self.tmp / "resume"
        dest.mkdir()
        target = dest / str(size)
        part = Path(str(target) + ".part")
        part.write_bytes(content_for(size)[:ONE_MIB])
        with open(part, "r+b") as handle:
            handle.truncate(size)
        state = {
            "version": 1,
            "mode": "multi",
            "url": url1,
            "final_url": url1,
            "path": str(target),
            "total_size": size,
            "etag": '"file-%d"' % size,
            "last_modified": LAST_MODIFIED,
            "supports_range": True,
            "connections": 2,
            "segments": [
                {"start": 0, "end": ONE_MIB, "done": ONE_MIB},
                {"start": ONE_MIB, "end": size, "done": 0},
            ],
            "created_at": date_string(),
            "updated_at": date_string(),
        }
        Path(str(target) + ".part.json").write_text(
            json.dumps(state), encoding="utf-8"
        )
        result = self.run_urls([url1, url2], "-d", str(dest))
        doc = self.assert_batch_envelope(result, 0)
        self.assertIs(doc["ok"], True)
        first, second = doc["files"]
        self.assertEqual(first["status"], "resumed")
        self.assertEqual(first["resumed_from_bytes"], ONE_MIB)
        self.assertIs(first["restarted"], False)
        self.assertEqual(sha256_file(target), sha256_for(size))
        self.assertEqual(second["status"], "downloaded")
        self.assertEqual(sha256_file(dest / "1024"), sha256_for(1024))

        # Rerunning the same batch is idempotent: everything already exists.
        rerun = self.run_urls([url1, url2], "-d", str(dest))
        doc2 = self.assert_batch_envelope(rerun, 0)
        self.assertEqual(
            [file_doc["status"] for file_doc in doc2["files"]],
            ["already_exists", "already_exists"],
        )


# ---------------------------------------------------------------------------
# CLI / usage / JSON error schema
# ---------------------------------------------------------------------------


class TestCliAndUsage(DownloaderTestCase):
    def test_help_works_under_python_S(self) -> None:
        argv = [sys.executable, "-S", str(DOWNLOAD_PY), "--help"]
        result = self.run_raw(argv)
        self.assertEqual(result.returncode, 0, result.failure_message("--help failed"))
        self.assertIn("--connections", result.stdout)
        self.assertIn("--min-chunk-size", result.stdout)
        self.assertIn("--no-range", result.stdout)

    def test_version_flag(self) -> None:
        result = self.run_raw([sys.executable, str(DOWNLOAD_PY), "--version"])
        self.assertEqual(result.returncode, 0, result.failure_message("--version failed"))
        self.assertTrue(result.stdout.strip().startswith("multithread-download"))

    def test_bad_url_scheme_json_error_schema(self) -> None:
        result = self.run_dl("ftp://example.invalid/file.bin")
        doc = self.assert_error(result, 2, {"bad_url"})
        self.assertEqual(set(doc), set(RESULT_KEYS))
        self.assertEqual(doc["status"], "error")
        self.assertIsNone(doc["final_url"])
        self.assertIsNone(doc["path"])
        self.assertIsNone(doc["total_bytes"])
        self.assertEqual(doc["bytes"], 0)
        self.assertIsNone(doc["sha256"])
        self.assertIsNone(doc["range_supported"])
        self.assertEqual(doc["resumed_from_bytes"], 0)
        self.assertIs(doc["restarted"], False)
        self.assertIn("ERROR", result.stderr)

    def test_probe_failure_json_error_schema(self) -> None:
        # Reserve a port and close it so the connection is guaranteed refused.
        sock = socket.socket()
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        sock.close()
        url = "http://127.0.0.1:%d/file/1024" % port
        result = self.run_dl(url, timeout=90)
        doc = self.assert_error(result, 3, {"probe_failed"})
        self.assertIsNone(doc["final_url"])
        self.assertIsNone(doc["path"])
        self.assertIn("ERROR", result.stderr)

    def test_invalid_connection_count_is_usage_error(self) -> None:
        for bad in ("0", "33"):
            with self.subTest(connections=bad):
                result = self.run_dl(
                    self.url_for("/file/1024"), "-n", bad
                )
                doc = self.assert_error(result, 2, {"usage"})
                self.assertEqual(doc["status"], "error")

    def test_output_and_dir_are_mutually_exclusive(self) -> None:
        result = self.run_dl(
            self.url_for("/file/1024"),
            "-o",
            str(self.tmp / "x.bin"),
            "-d",
            str(self.tmp),
        )
        self.assertEqual(result.returncode, 2, result.failure_message("expected usage error"))
        self.assertIn("not allowed", result.stderr.lower())
        self.assertEqual(result.stdout.strip(), "", "argparse usage errors must not emit JSON")

    def test_invalid_min_chunk_size(self) -> None:
        result = self.run_dl(self.url_for("/file/1024"), "--min-chunk-size", "banana")
        self.assertEqual(result.returncode, 2, result.failure_message("expected usage error"))
        self.assertIn("size", result.stderr.lower())

    def test_invalid_header_is_usage_error(self) -> None:
        result = self.run_dl(self.url_for("/file/1024"), "-H", "missing-colon")
        self.assert_error(result, 2, {"usage"})

    def test_invalid_sha256_format_is_usage_error(self) -> None:
        result = self.run_dl(self.url_for("/file/1024"), "--sha256", "not-a-hash")
        self.assert_error(result, 2, {"usage"})


if __name__ == "__main__":  # pragma: no cover
    unittest.main(verbosity=2)
