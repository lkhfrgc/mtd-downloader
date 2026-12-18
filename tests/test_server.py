"""Deterministic local HTTP test server for the ``multithread-download`` tests.

Standard library only.  One :class:`TestServer` owns a
``ThreadingHTTPServer`` bound to ``127.0.0.1:0`` with HTTP/1.1 and a
thread-safe request log.  All payloads are generated deterministically so the
expected SHA-256 can be computed without the network.

Endpoints
---------
``/file/<size>``            Range-capable download with stable validators.
``/norange/<size>``         Ignores ``Range``, always answers ``200`` + full body.
``/chunked/<size>``         ``200``, ``Transfer-Encoding: chunked``, no length.
``/redirect?to=<url>``      ``302`` redirect (``status`` query overrides).
``/etag/<size>``            Range-capable; ETag is driven by a test-controlled
                            server generation (``flip_etag()``).
``/rate/<size>?bps=N``      Range-capable and throttled (global token bucket).
``/uneven/<size>?bps=N&slow_start=S&slow_bps=M``
                            ``/rate`` variant where the range starting exactly
                            at ``S`` is throttled to ``M`` B/s; used to verify
                            rate-based adaptive targeting / late rebalancing.
``/drop/<size>?at=N``       After ``arm_drop()`` the next non-probe body is cut
                            off after ``N`` bytes, then requests behave again.
``/rangelost/<size>``       Range requests are honoured until
                            ``arm_rangelost(after)`` flips the server to a
                            ``200`` full-body reply.
``/flaky429/<size>?fails=N`` ``429`` + ``Retry-After: 0`` for the first ``N``
                            requests to that path, then normal.
``/disposition/<size>``     ``Content-Disposition`` with an RFC 5987
                            ``filename*=UTF-8''`` name (``name``/``plain``
                            query parameters customise it).
``/auth/<size>``            Requires ``X-Test-Token``; ``401`` otherwise.
``/status/<code>``          Returns that HTTP status code.

The server never crashes a test run because a client closed a connection
early: broken pipes are swallowed and unexpected handler exceptions are
recorded in :attr:`TestServer.errors` instead of being printed.

Probe note: the contract's probe is HEAD followed by ``GET Range: bytes=0-0``.
The ``/drop`` control ignores responses whose body would be one byte, so a
probe can never consume the armed drop.
"""

from __future__ import annotations

import hashlib
import http.server
import threading
import time
import traceback
import urllib.parse

__all__ = [
    "ONE_MIB",
    "LAST_MODIFIED",
    "TestServer",
    "content_for",
    "parse_range_header",
    "sha256_for",
    "start_test_server",
]

ONE_MIB = 1024 * 1024

#: Fixed HTTP-date served for every payload (strong, stable validator).
LAST_MODIFIED = "Wed, 21 Oct 2026 07:28:00 GMT"

#: Default RFC 5987 attachment name for ``/disposition`` (non-ASCII on purpose).
DEFAULT_DISPOSITION_NAME = "\u62a5\u544a \u6570\u636e.bin"  # "报告 数据.bin"

CHUNK_SIZE = 16 * 1024

# ---------------------------------------------------------------------------
# Deterministic payloads
# ---------------------------------------------------------------------------

_BLOCK = bytes(range(256)) * 4  # 1 KiB deterministic block
_content_cache: dict[int, bytes] = {}
_content_lock = threading.Lock()


def content_for(size: int) -> bytes:
    """Return deterministic content of exactly *size* bytes.

    The same size always yields the same bytes, in this process and across
    processes, which lets tests compute the expected SHA-256 directly.
    """
    if not isinstance(size, int) or size < 0:
        raise ValueError("size must be a non-negative int")
    with _content_lock:
        data = _content_cache.get(size)
        if data is None:
            whole, remainder = divmod(size, len(_BLOCK))
            data = _BLOCK * whole + _BLOCK[:remainder]
            _content_cache[size] = data
        return data


def sha256_for(size: int) -> str:
    """Return the lower-case hex SHA-256 of :func:`content_for` (size)."""
    return hashlib.sha256(content_for(size)).hexdigest()


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


class _ClientGone(Exception):
    """The client closed the connection while the server was writing."""


class _BadRequest(Exception):
    """The request path/query could not be interpreted."""


class _UnsatisfiableRange(Exception):
    """The requested range cannot be satisfied (HTTP 416)."""


class TokenBucket:
    """A thread-safe global token bucket used to throttle ``/rate``."""

    def __init__(self, bytes_per_second: float) -> None:
        if bytes_per_second <= 0:
            raise ValueError("bytes_per_second must be positive")
        self.rate = float(bytes_per_second)
        self._tokens = 0.0
        self._last = time.monotonic()
        self._lock = threading.Lock()

    def acquire(self, amount: int) -> None:
        if amount <= 0:
            return
        while amount > 0:
            with self._lock:
                now = time.monotonic()
                elapsed = now - self._last
                if elapsed > 0:
                    self._tokens = min(self.rate, self._tokens + elapsed * self.rate)
                    self._last = now
                taken = min(amount, self._tokens)
                self._tokens -= taken
                amount -= int(taken)
            if amount > 0:
                time.sleep(min(0.25, amount / self.rate))


def parse_range_header(value: str | None, size: int):
    """Parse a single-range ``Range`` header.

    Returns ``(start, end)`` inclusive, or ``None`` when the header should be
    ignored (absent/multi-range/malformed).  Raises
    :class:`_UnsatisfiableRange` when the range is syntactically valid but
    cannot be satisfied.
    """
    if not value:
        return None
    spec = value.strip()
    if not spec.lower().startswith("bytes="):
        return None
    spec = spec[len("bytes="):].strip()
    if "," in spec or "-" not in spec:
        return None
    first, _, last = spec.partition("-")
    first, last = first.strip(), last.strip()
    if not first and not last:
        return None
    try:
        if not first:  # suffix range: bytes=-N
            suffix = int(last)
            if suffix == 0:
                raise _UnsatisfiableRange(value)
            suffix = min(suffix, size)
            if suffix <= 0:
                raise _UnsatisfiableRange(value)
            return (size - suffix, size - 1)
        start = int(first)
        if start < 0 or start >= size:
            raise _UnsatisfiableRange(value)
        end = size - 1 if not last else int(last)
        if end < start:
            raise _UnsatisfiableRange(value)
        return (start, min(end, size - 1))
    except ValueError as exc:
        raise _UnsatisfiableRange(value) from exc


def _content_disposition(name: str, plain: bool = False) -> str:
    """Build a Content-Disposition header value (RFC 6266 / RFC 5987)."""
    try:
        fallback = name.encode("ascii", "replace").decode("ascii")
    except Exception:  # pragma: no cover - defensive
        fallback = "download"
    fallback = fallback.replace("\\", "_").replace('"', "'") or "download"
    if plain:
        return 'attachment; filename="%s"' % fallback
    encoded = urllib.parse.quote(name, safe="")
    return "attachment; filename=\"%s\"; filename*=UTF-8''%s" % (fallback, encoded)


# ---------------------------------------------------------------------------
# Server
# ---------------------------------------------------------------------------


class TestServer(http.server.ThreadingHTTPServer):
    """Threaded HTTP/1.1 test server with a thread-safe request log."""

    daemon_threads = True
    allow_reuse_address = True
    request_queue_size = 128

    def __init__(self, host: str = "127.0.0.1", port: int = 0) -> None:
        super().__init__((host, port), _TestHTTPRequestHandler)
        self._lock = threading.Lock()
        self.requests: list[dict] = []
        self.errors: list[str] = []
        self._thread: threading.Thread | None = None
        # Test-controlled endpoint state.
        self._etag_generation = 1
        self._rangelost_after: int | None = None
        self._rangelost_count = 0
        self._drop_at: int | None = None
        self._drop_consumed = True
        self._drop_happened = False
        self._range_retry_remaining = 0
        self._range_retry_status = 429
        self._rate_buckets: dict[float, TokenBucket] = {}
        self._flaky_counts: dict[str, int] = {}
        # Live body-serving GET concurrency (adaptive workers).  The maximum is
        # what the adaptive contract bounds by ``-n``.
        self._active_data_requests = 0
        self.max_data_concurrency = 0

    # -- lifecycle ---------------------------------------------------------

    def start(self) -> "TestServer":
        if self._thread is None:
            self._thread = threading.Thread(
                target=self.serve_forever,
                kwargs={"poll_interval": 0.02},
                name="mt-test-server",
                daemon=True,
            )
            self._thread.start()
        return self

    def stop(self) -> None:
        try:
            self.shutdown()
        except Exception:  # pragma: no cover - already stopped
            pass
        try:
            self.server_close()
        finally:
            if self._thread is not None:
                self._thread.join(timeout=5.0)
                self._thread = None

    def __enter__(self) -> "TestServer":
        return self.start()

    def __exit__(self, *exc_info) -> None:
        self.stop()

    @property
    def port(self) -> int:
        return self.server_address[1]

    @property
    def url(self) -> str:
        return "http://127.0.0.1:%d" % self.port

    def url_for(self, path: str) -> str:
        if not path.startswith("/"):
            path = "/" + path
        return self.url + path

    # -- request log -------------------------------------------------------

    def record(self, entry: dict) -> dict:
        with self._lock:
            self.requests.append(entry)
        return entry

    def update(self, entry: dict, **fields) -> None:
        with self._lock:
            entry.update(fields)

    def note_aborted(self, entry: dict) -> None:
        with self._lock:
            entry["aborted"] = True
            entry.setdefault("status", entry.get("status"))

    def record_error(self, text: str) -> None:
        with self._lock:
            self.errors.append(text)

    def snapshot_requests(self) -> list[dict]:
        with self._lock:
            return list(self.requests)

    def clear_requests(self) -> None:
        with self._lock:
            self.requests.clear()

    def requests_for(
        self,
        path_prefix: str | None = None,
        method: str | None = None,
        status: int | None = None,
    ) -> list[dict]:
        method = method.upper() if method else None
        result = []
        for entry in self.snapshot_requests():
            if path_prefix is not None and not entry["decoded_path"].startswith(
                path_prefix
            ):
                continue
            if method is not None and entry["method"] != method:
                continue
            if status is not None and entry.get("status") != status:
                continue
            result.append(entry)
        return result

    def count_requests(
        self,
        path_prefix: str | None = None,
        method: str | None = None,
        status: int | None = None,
    ) -> int:
        return len(self.requests_for(path_prefix, method, status))

    def wait_for_request(self, predicate, timeout: float = 10.0, poll: float = 0.005):
        """Wait until a logged request satisfies *predicate*; return it."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            for entry in self.snapshot_requests():
                try:
                    if predicate(entry):
                        return entry
                except Exception:  # pragma: no cover - predicate bug
                    pass
            time.sleep(poll)
        return None

    def wait_for(self, predicate, timeout: float = 10.0, poll: float = 0.01) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                if predicate():
                    return True
            except Exception:  # pragma: no cover - predicate bug
                pass
            time.sleep(poll)
        return False

    # -- test-controlled endpoint state ------------------------------------

    def reset(self) -> None:
        """Reset the request log and every controllable endpoint behaviour."""
        with self._lock:
            self.requests.clear()
            self.errors.clear()
            self._etag_generation = 1
            self._rangelost_after = None
            self._rangelost_count = 0
            self._drop_at = None
            self._drop_consumed = True
            self._drop_happened = False
            self._range_retry_remaining = 0
            self._range_retry_status = 429
            self._rate_buckets.clear()
            self._flaky_counts.clear()
            self._active_data_requests = 0
            self.max_data_concurrency = 0

    # -- live worker concurrency -------------------------------------------

    def begin_data_request(self) -> None:
        with self._lock:
            self._active_data_requests += 1
            if self._active_data_requests > self.max_data_concurrency:
                self.max_data_concurrency = self._active_data_requests

    def end_data_request(self) -> None:
        with self._lock:
            if self._active_data_requests > 0:
                self._active_data_requests -= 1

    def data_concurrency(self) -> tuple[int, int]:
        """Return ``(active, max_seen)`` body-serving GET concurrency."""
        with self._lock:
            return self._active_data_requests, self.max_data_concurrency

    def etag_generation(self) -> int:
        with self._lock:
            return self._etag_generation

    def flip_etag(self) -> int:
        """Advance the ETag generation; ``/etag`` validators change once."""
        with self._lock:
            self._etag_generation += 1
            return self._etag_generation

    def arm_drop(self, at: int = 64 * 1024) -> None:
        """Cut the next non-probe body off after *at* bytes (one shot)."""
        with self._lock:
            self._drop_at = at
            self._drop_consumed = False
            self._drop_happened = False

    def drop_armed(self) -> int | None:
        with self._lock:
            if self._drop_consumed:
                return None
            return self._drop_at

    def drop_happened(self) -> bool:
        with self._lock:
            return self._drop_happened

    def consume_drop(self) -> None:
        with self._lock:
            self._drop_consumed = True
            self._drop_happened = True

    def arm_rangelost(self, after: int = 3) -> None:
        """Allow *after* range requests, then answer range requests with 200."""
        with self._lock:
            self._rangelost_after = after
            self._rangelost_count = 0

    def disarm_rangelost(self) -> None:
        with self._lock:
            self._rangelost_after = None
            self._rangelost_count = 0

    def note_rangelost_request(self) -> bool:
        """Record a range request; return True when the range must be honoured."""
        with self._lock:
            self._rangelost_count += 1
            if self._rangelost_after is None:
                return True
            return self._rangelost_count <= self._rangelost_after

    def arm_range_retry(self, count: int = 1, status: int = 429) -> None:
        """Make the next *count* non-probe range requests return *status*."""
        with self._lock:
            self._range_retry_remaining = int(count)
            self._range_retry_status = int(status)

    def take_range_retry(self) -> int | None:
        with self._lock:
            if self._range_retry_remaining > 0:
                self._range_retry_remaining -= 1
                return self._range_retry_status
            return None

    def note_flaky_request(self, path: str, fails: int) -> bool:
        """Return True while the first *fails* requests to *path* should 429."""
        with self._lock:
            count = self._flaky_counts.get(path, 0) + 1
            self._flaky_counts[path] = count
            return count <= fails

    def bucket_for(self, bps: float) -> TokenBucket:
        with self._lock:
            bucket = self._rate_buckets.get(float(bps))
            if bucket is None:
                bucket = TokenBucket(bps)
                self._rate_buckets[float(bps)] = bucket
            return bucket

    # -- errors ------------------------------------------------------------

    def handle_error(self, request, client_address) -> None:
        # Never let a broken client connection spam the test output.
        self.record_error(traceback.format_exc())


def start_test_server(host: str = "127.0.0.1", port: int = 0) -> TestServer:
    """Create and start a :class:`TestServer` (convenience helper)."""
    return TestServer(host, port).start()


# ---------------------------------------------------------------------------
# Request handler
# ---------------------------------------------------------------------------


class _TestHTTPRequestHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "MTDownloadTestServer/1.0"
    sys_version = ""
    timeout = 30.0

    server: TestServer

    # Keep the test output clean; structured logging happens via TestServer.
    def log_message(self, format, *args) -> None:  # noqa: A002 - stdlib API
        pass

    def finish(self) -> None:
        try:
            super().finish()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def do_GET(self) -> None:  # noqa: N802 - stdlib API
        self._dispatch("GET")

    def do_HEAD(self) -> None:  # noqa: N802 - stdlib API
        self._dispatch("HEAD")

    # -- dispatch ----------------------------------------------------------

    def _dispatch(self, method: str) -> None:
        # Track how many body-serving GETs are in flight at once.  Probe
        # requests (``Range: bytes=0-0``) and HEAD requests are not worker
        # downloads and are excluded.
        is_data_request = (
            method == "GET" and self.headers.get("Range") != "bytes=0-0"
        )
        if is_data_request:
            self.server.begin_data_request()
        try:
            self._dispatch_impl(method)
        finally:
            if is_data_request:
                self.server.end_data_request()

    def _dispatch_impl(self, method: str) -> None:
        entry = None
        try:
            split = urllib.parse.urlsplit(self.path)
            entry = {
                "method": method,
                "raw_path": self.path,
                "decoded_path": urllib.parse.unquote(split.path),
                "query": urllib.parse.parse_qs(split.query, keep_blank_values=True),
                "headers": {key.lower(): value for key, value in self.headers.items()},
                "range": self.headers.get("Range"),
                "if_range": self.headers.get("If-Range"),
                "status": None,
                "bytes_sent": 0,
                "started": time.time(),
            }
            self.server.record(entry)
            self._route(entry, method)
        except _ClientGone:
            if entry is not None:
                self.server.note_aborted(entry)
            self.close_connection = True
        except (BrokenPipeError, ConnectionResetError, OSError):
            if entry is not None:
                self.server.note_aborted(entry)
            self.close_connection = True
        except _BadRequest as exc:
            try:
                self._send_simple(entry, 400, ("bad request: %s\n" % exc).encode(), head=method == "HEAD")
            except OSError:
                self.close_connection = True
        except Exception:
            self.server.record_error(traceback.format_exc())
            try:
                self._send_simple(entry, 500, b"internal test-server error\n", head=method == "HEAD")
            except OSError:
                self.close_connection = True
            self.close_connection = True

    def _route(self, entry: dict, method: str) -> None:
        head = method == "HEAD"
        parts = [part for part in entry["decoded_path"].split("/") if part]
        query = entry["query"]

        if not parts:
            self._send_simple(entry, 200, b"multithread-download test server\n", head=head)
            return

        kind = parts[0].lower()
        try:
            if kind == "file":
                size = self._size_arg(parts, query)
                bps = self._int_query(query, "bps", required=False)
                self._serve_file(
                    entry, head, size, etag='"file-%d"' % size, throttle_bps=bps
                )
            elif kind == "etag":
                size = self._size_arg(parts, query)
                bps = self._int_query(query, "bps", required=False)
                generation = self.server.etag_generation()
                self._serve_file(
                    entry,
                    head,
                    size,
                    etag='"etag-gen-%d"' % generation,
                    throttle_bps=bps,
                )
            elif kind == "norange":
                size = self._size_arg(parts, query)
                self._serve_file(entry, head, size, allow_range=False)
            elif kind in ("rate", "uneven"):
                size = self._size_arg(parts, query)
                bps = self._int_query(query, "bps", required=True)
                slow_bps = self._int_query(query, "slow_bps", required=False)
                slow_start = self._int_query(query, "slow_start", required=False)
                uneven = (slow_bps, slow_start) if slow_bps else None
                self._serve_file(
                    entry,
                    head,
                    size,
                    etag='"%s-%d"' % (kind, size),
                    throttle_bps=bps,
                    uneven_throttle=uneven,
                )
            elif kind == "rangelost":
                size = self._size_arg(parts, query)
                bps = self._int_query(query, "bps", required=False)
                self._serve_file(
                    entry,
                    head,
                    size,
                    rangelost=True,
                    throttle_bps=bps,
                )
            elif kind == "drop":
                size = self._size_arg(parts, query)
                at = self._int_query(query, "at", required=False, default=64 * 1024)
                self._serve_file(entry, head, size, arm_drop_at=at)
            elif kind == "chunked":
                size = self._size_arg(parts, query)
                self._serve_chunked(entry, head, size)
            elif kind == "redirect":
                self._serve_redirect(entry, head, query)
            elif kind == "disposition":
                size = self._size_arg(parts, query)
                name = query.get("name", [DEFAULT_DISPOSITION_NAME])[0]
                plain = query.get("plain", ["0"])[0] in ("1", "true", "yes")
                self._serve_file(
                    entry,
                    head,
                    size,
                    content_disposition=_content_disposition(name, plain=plain),
                )
            elif kind == "auth":
                size = self._size_arg(parts, query)
                expected = query.get("token", ["secret-token"])[0]
                supplied = entry["headers"].get("x-test-token")
                if supplied != expected:
                    self._serve_unauthorized(entry, head)
                else:
                    self._serve_file(entry, head, size)
            elif kind == "status":
                code = int(parts[1]) if len(parts) > 1 else 500
                self._serve_status(entry, head, code)
            elif kind == "flaky429":
                size = self._size_arg(parts, query)
                fails = self._int_query(query, "fails", required=False, default=2)
                if self.server.note_flaky_request(entry["decoded_path"], fails):
                    self._serve_retry(entry, head, 429)
                else:
                    self._serve_file(entry, head, size)
            else:
                self._send_simple(entry, 404, b"unknown test-server endpoint\n", head=head)
        except ValueError as exc:
            raise _BadRequest(str(exc)) from exc

    # -- argument helpers --------------------------------------------------

    @staticmethod
    def _size_arg(parts: list[str], query: dict) -> int:
        if len(parts) > 1:
            try:
                return int(parts[1])
            except ValueError as exc:
                raise _BadRequest("bad size %r" % parts[1]) from exc
        if "size" in query:
            return int(query["size"][0])
        raise _BadRequest("missing size")

    @staticmethod
    def _int_query(query: dict, name: str, *, required: bool, default: int = 0) -> int:
        if name not in query:
            if required:
                raise _BadRequest("missing %s" % name)
            return default
        try:
            return int(query[name][0])
        except (TypeError, ValueError) as exc:
            raise _BadRequest("bad %s" % name) from exc

    # -- low level writing -------------------------------------------------

    def _write(self, data: bytes) -> None:
        try:
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError, OSError) as exc:
            raise _ClientGone() from exc

    def _flush(self) -> None:
        try:
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError) as exc:
            raise _ClientGone() from exc

    def _finish_entry(self, entry: dict, status: int, bytes_sent: int = 0) -> None:
        if entry is not None:
            self.server.update(
                entry,
                status=status,
                bytes_sent=bytes_sent,
                finished=time.time(),
            )

    def _send_simple(
        self,
        entry: dict,
        status: int,
        body: bytes,
        *,
        head: bool,
        content_type: str = "text/plain; charset=utf-8",
        extra_headers: list[tuple[str, str]] | None = None,
    ) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        for key, value in extra_headers or []:
            self.send_header(key, value)
        self.end_headers()
        if not head and body:
            self._write(body)
        self._finish_entry(entry, status, 0 if head else len(body))

    # -- endpoints ---------------------------------------------------------

    def _serve_file(
        self,
        entry: dict,
        head: bool,
        size: int,
        *,
        allow_range: bool = True,
        rangelost: bool = False,
        throttle_bps: int | None = None,
        uneven_throttle: tuple[int, int] | None = None,
        etag: str | None = None,
        content_disposition: str | None = None,
        arm_drop_at: int | None = None,
    ) -> None:
        server = self.server
        data = content_for(size)
        if etag is None:
            etag = '"file-%d"' % size

        status = 200
        start, end = 0, size
        content_range = None
        requested_range = entry["range"] if allow_range else None
        range_len = 1

        if requested_range:
            try:
                parsed = parse_range_header(requested_range, size)
            except _UnsatisfiableRange:
                self._serve_range_not_satisfiable(entry, head, size)
                return
            if parsed is not None:
                range_len = parsed[1] - parsed[0] + 1
                honour = True
                if rangelost and not server.note_rangelost_request():
                    honour = False
                if honour:
                    if_range = entry["if_range"]
                    if if_range and not self._if_range_matches(if_range, etag):
                        honour = False
                if honour:
                    status = 206
                    start, end = parsed[0], parsed[1] + 1
                    content_range = "bytes %d-%d/%d" % (parsed[0], parsed[1], size)

        # Non-probe range requests may be armed to fail with 429/503 once.
        if range_len > 1 and not head:
            retry_status = server.take_range_retry()
            if retry_status is not None:
                self._serve_retry(entry, head, retry_status)
                return

        body = data[start:end]
        body_len = len(body)

        # The /drop endpoint's query parameter arms the drop once when the test
        # has not armed it explicitly; the drop never re-arms itself.
        if arm_drop_at is not None and not head and body_len > arm_drop_at:
            if server.drop_armed() is None and not server.drop_happened():
                server.arm_drop(arm_drop_at)

        drop_at = server.drop_armed() if not head else None
        dropping = drop_at is not None and body_len > drop_at

        self.send_response(status)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(body_len))
        if allow_range:
            self.send_header("Accept-Ranges", "bytes")
        else:
            self.send_header("Accept-Ranges", "none")
        self.send_header("ETag", etag)
        self.send_header("Last-Modified", LAST_MODIFIED)
        if content_range:
            self.send_header("Content-Range", content_range)
        if content_disposition:
            self.send_header("Content-Disposition", content_disposition)
        self.end_headers()

        if head:
            self._finish_entry(entry, status)
            return

        sent = 0
        if dropping:
            server.consume_drop()
            self._write(body[:drop_at])
            sent = drop_at
            self._flush()
            self.server.update(entry, dropped=True)
            self.close_connection = True
            self._finish_entry(entry, status, sent)
            return

        # ``/uneven`` throttles the range that starts exactly at *slow_start*
        # much more than every other range; this makes one worker lag behind so
        # adaptive rate-based targeting and late-phase rebalancing can be
        # observed deterministically.
        bucket_rate = throttle_bps
        if uneven_throttle is not None and start == uneven_throttle[1]:
            bucket_rate = uneven_throttle[0]
        bucket = server.bucket_for(bucket_rate) if bucket_rate else None
        for offset in range(0, body_len, CHUNK_SIZE):
            chunk = body[offset:offset + CHUNK_SIZE]
            if bucket is not None:
                bucket.acquire(len(chunk))
            self._write(chunk)
            sent += len(chunk)
        self._finish_entry(entry, status, sent)

    def _serve_range_not_satisfiable(self, entry: dict, head: bool, size: int) -> None:
        self.send_response(416)
        self.send_header("Content-Range", "bytes */%d" % size)
        self.send_header("Content-Length", "0")
        self.end_headers()
        self._finish_entry(entry, 416)

    def _serve_chunked(self, entry: dict, head: bool, size: int) -> None:
        data = content_for(size)
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        if head:
            self._finish_entry(entry, 200)
            return
        sent = 0
        for offset in range(0, len(data), CHUNK_SIZE):
            chunk = data[offset:offset + CHUNK_SIZE]
            self._write(b"%x\r\n" % len(chunk) + chunk + b"\r\n")
            sent += len(chunk)
        self._write(b"0\r\n\r\n")
        self._flush()
        self._finish_entry(entry, 200, sent)

    def _serve_redirect(self, entry: dict, head: bool, query: dict) -> None:
        target = query.get("to", ["/file/1024"])[0]
        code = int(query.get("status", ["302"])[0])
        if not target:
            target = "/file/1024"
        body = b""
        self.send_response(code)
        self.send_header("Location", target)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self._finish_entry(entry, code, 0)

    def _serve_unauthorized(self, entry: dict, head: bool) -> None:
        body = b"authentication required\n"
        self._send_simple(
            entry,
            401,
            body,
            head=head,
            extra_headers=[("WWW-Authenticate", 'Bearer realm="mt-test"')],
        )

    def _serve_retry(self, entry: dict, head: bool, status: int) -> None:
        body = b"retry later\n"
        self._send_simple(
            entry,
            status,
            body,
            head=head,
            extra_headers=[("Retry-After", "0")],
        )

    def _serve_status(self, entry: dict, head: bool, code: int) -> None:
        if code in (204, 304):
            self.send_response(code)
            self.end_headers()
            self._finish_entry(entry, code)
            return
        body = ("status %d\n" % code).encode("ascii")
        self._send_simple(entry, code, body, head=head)

    @staticmethod
    def _if_range_matches(value: str, etag: str) -> bool:
        value = value.strip()
        if not value:
            return False
        if value.startswith("W/"):
            # Weak validators must not be used for range requests.
            return False
        return value == etag or value == LAST_MODIFIED


# ---------------------------------------------------------------------------
# Protocol self-tests (run by tests/run.py through unittest discovery)
# ---------------------------------------------------------------------------

import http.client  # noqa: E402  (kept at the bottom to keep the module tidy)
import unittest  # noqa: E402


class TestServerProtocol(unittest.TestCase):
    """Sanity checks for the deterministic test server itself."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.server = TestServer().start()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.server.stop()

    def setUp(self) -> None:
        self.server.reset()

    # -- helpers -----------------------------------------------------------

    def request(self, path: str, method: str = "GET", headers: dict | None = None):
        conn = http.client.HTTPConnection("127.0.0.1", self.server.port, timeout=10)
        try:
            conn.request(method, path, headers=headers or {})
            response = conn.getresponse()
            body = response.read()
            return response, body
        finally:
            conn.close()

    # -- tests -------------------------------------------------------------

    def test_head_reports_length_and_validators(self) -> None:
        response, body = self.request("/file/4096", method="HEAD")
        self.assertEqual(response.status, 200)
        self.assertEqual(response.getheader("Content-Length"), "4096")
        self.assertEqual(response.getheader("Accept-Ranges"), "bytes")
        self.assertTrue(response.getheader("ETag"))
        self.assertEqual(response.getheader("Last-Modified"), LAST_MODIFIED)
        self.assertEqual(body, b"")

    def test_range_request_returns_206(self) -> None:
        response, body = self.request("/file/4096", headers={"Range": "bytes=100-199"})
        self.assertEqual(response.status, 206)
        self.assertEqual(response.getheader("Content-Range"), "bytes 100-199/4096")
        self.assertEqual(response.getheader("Content-Length"), "100")
        self.assertEqual(body, content_for(4096)[100:200])

    def test_suffix_and_open_ranges(self) -> None:
        response, body = self.request("/file/4096", headers={"Range": "bytes=-10"})
        self.assertEqual(response.status, 206)
        self.assertEqual(body, content_for(4096)[-10:])
        response, body = self.request("/file/4096", headers={"Range": "bytes=4000-"})
        self.assertEqual(response.status, 206)
        self.assertEqual(body, content_for(4096)[4000:])

    def test_unsatisfiable_range_is_416(self) -> None:
        response, _ = self.request("/file/1024", headers={"Range": "bytes=9999-"})
        self.assertEqual(response.status, 416)
        self.assertEqual(response.getheader("Content-Range"), "bytes */1024")

    def test_norange_ignores_range(self) -> None:
        response, body = self.request("/norange/2048", headers={"Range": "bytes=0-9"})
        self.assertEqual(response.status, 200)
        self.assertEqual(len(body), 2048)
        self.assertEqual(body, content_for(2048))

    def test_chunked_response_has_no_length(self) -> None:
        response, body = self.request("/chunked/5000")
        self.assertEqual(response.status, 200)
        self.assertIsNone(response.getheader("Content-Length"))
        self.assertEqual(response.getheader("Transfer-Encoding"), "chunked")
        self.assertEqual(body, content_for(5000))

    def test_redirect_points_at_target(self) -> None:
        response, _ = self.request("/redirect?to=/file/1024")
        self.assertEqual(response.status, 302)
        self.assertEqual(response.getheader("Location"), "/file/1024")

    def test_etag_changes_only_when_flipped(self) -> None:
        first_response, _ = self.request("/etag/64", method="HEAD")
        second_response, _ = self.request("/etag/64", method="HEAD")
        first = first_response.getheader("ETag")
        second = second_response.getheader("ETag")
        self.assertTrue(first)
        self.assertEqual(first, second)
        self.server.flip_etag()
        third_response, _ = self.request("/etag/64", method="HEAD")
        third = third_response.getheader("ETag")
        self.assertNotEqual(first, third)

    def test_drop_cuts_off_once(self) -> None:
        self.server.arm_drop(1000)
        with self.assertRaises((http.client.IncompleteRead, ConnectionError)):
            response, _ = self.request("/drop/100000")
            self.assertIsNone(response)  # pragma: no cover
        response, body = self.request("/drop/100000")
        self.assertEqual(response.status, 200)
        self.assertEqual(len(body), 100000)

    def test_rangelost_serves_ranges_until_armed(self) -> None:
        response, _ = self.request("/rangelost/4096", headers={"Range": "bytes=0-0"})
        self.assertEqual(response.status, 206)
        self.server.arm_rangelost(after=2)
        response, _ = self.request("/rangelost/4096", headers={"Range": "bytes=0-0"})
        self.assertEqual(response.status, 206)  # request #1 <= after
        response, _ = self.request("/rangelost/4096", headers={"Range": "bytes=0-0"})
        self.assertEqual(response.status, 206)  # request #2 <= after
        response, body = self.request(
            "/rangelost/4096", headers={"Range": "bytes=0-0"}
        )
        self.assertEqual(response.status, 200)  # request #3 > after
        self.assertEqual(len(body), 4096)

    def test_flaky429_then_success(self) -> None:
        for _ in range(2):
            response, _ = self.request("/flaky429/1024?fails=2")
            self.assertEqual(response.status, 429)
            self.assertEqual(response.getheader("Retry-After"), "0")
        response, body = self.request("/flaky429/1024?fails=2")
        self.assertEqual(response.status, 200)
        self.assertEqual(body, content_for(1024))

    def test_disposition_header_is_rfc5987(self) -> None:
        response, _ = self.request("/disposition/64", method="HEAD")
        header = response.getheader("Content-Disposition")
        self.assertIn("filename*=UTF-8''", header)

    def test_auth_requires_token(self) -> None:
        response, _ = self.request("/auth/1024", method="HEAD")
        self.assertEqual(response.status, 401)
        response, _ = self.request(
            "/auth/1024", method="HEAD", headers={"X-Test-Token": "secret-token"}
        )
        self.assertEqual(response.status, 200)

    def test_status_endpoint(self) -> None:
        response, _ = self.request("/status/404")
        self.assertEqual(response.status, 404)

    def test_content_is_deterministic(self) -> None:
        self.assertEqual(content_for(4096), content_for(4096))
        self.assertNotEqual(content_for(4096), content_for(4097))
        self.assertEqual(len(content_for(12345)), 12345)

    def test_request_log_is_populated(self) -> None:
        self.request("/file/128", method="HEAD")
        self.request("/file/128", headers={"Range": "bytes=0-0"})
        entries = self.server.requests_for("/file/128")
        self.assertEqual(len(entries), 2)
        self.assertEqual(entries[0]["method"], "HEAD")
        self.assertEqual(entries[1]["range"], "bytes=0-0")

    def test_uneven_endpoint_throttles_only_slow_start(self) -> None:
        fast_started = time.monotonic()
        response, body = self.request(
            "/uneven/2097152?bps=8388608&slow_start=0&slow_bps=131072",
            headers={"Range": "bytes=1048576-1114111"},
        )
        fast_elapsed = time.monotonic() - fast_started
        self.assertEqual(response.status, 206)
        self.assertEqual(body, content_for(2097152)[1048576:1114112])

        slow_started = time.monotonic()
        response, body = self.request(
            "/uneven/2097152?bps=8388608&slow_start=0&slow_bps=131072",
            headers={"Range": "bytes=0-65535"},
        )
        slow_elapsed = time.monotonic() - slow_started
        self.assertEqual(response.status, 206)
        self.assertEqual(body, content_for(2097152)[:65536])
        self.assertGreaterEqual(
            slow_elapsed, 0.4, "the slow_start range must be throttled"
        )
        self.assertGreater(
            slow_elapsed, fast_elapsed * 2, "only the slow_start range should be slow"
        )

    def test_concurrency_tracking_counts_body_gets(self) -> None:
        def fetch() -> None:
            conn = http.client.HTTPConnection("127.0.0.1", self.server.port, timeout=10)
            try:
                conn.request(
                    "GET",
                    "/rate/262144?bps=1048576",
                    headers={"Range": "bytes=0-262143"},
                )
                response = conn.getresponse()
                response.read()
            finally:
                conn.close()

        threads = [threading.Thread(target=fetch) for _ in range(2)]
        for thread in threads:
            thread.start()
        saw_two = self.server.wait_for(
            lambda: self.server.data_concurrency()[1] >= 2, timeout=5.0
        )
        for thread in threads:
            thread.join(timeout=10)
        self.assertTrue(saw_two, "two concurrent body GETs were not observed")
        self.assertEqual(self.server.data_concurrency()[0], 0)
        # A HEAD request and a probe (bytes=0-0) are not worker downloads.
        self.request("/file/64", method="HEAD")
        self.request("/file/64", headers={"Range": "bytes=0-0"})
        self.assertEqual(self.server.max_data_concurrency, 2)

    def test_broken_pipe_does_not_record_errors(self) -> None:
        # Ask for a large body, read a few bytes and slam the connection shut.
        conn = http.client.HTTPConnection("127.0.0.1", self.server.port, timeout=10)
        try:
            conn.request("GET", "/rate/4194304?bps=1048576", headers={"Range": "bytes=0-"})
            response = conn.getresponse()
            response.read(10)
        finally:
            conn.close()
        time.sleep(0.2)
        self.assertEqual(self.server.errors, [])


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
