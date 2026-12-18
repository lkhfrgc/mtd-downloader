#!/usr/bin/env python3
"""multithread-download - resumable multi-connection HTTP(S) downloader.

Stdlib only (Python 3.8+). The frozen CLI/behavior contract lives in CONTRACT.md.

Design highlights:
  * probe -> plan segments -> parallel HTTP Range workers -> verify -> atomic rename
  * per-segment durable state (``<out>.part.json``) enables multi-breakpoint resume
  * a dead-PID lock is reclaimed automatically, so kill-and-resume always works
  * single-stream fallback for servers that do not support Range
"""

from __future__ import annotations

import argparse
import base64
import copy
import hashlib
import http.client
import json
import os
import random
import re
import shutil
import signal
import socket
import ssl
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime

VERSION = "1.2.0"
PROG = "multithread-download"
DEFAULT_UA = (
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36"
)
BLOCK = 64 * 1024
HASH_BLOCK = 1024 * 1024
DEFAULT_MIN_CHUNK = 1024 * 1024
MAX_CONNECTIONS = 32
ADAPTIVE_SPLIT_INTERVAL = 0.35
ADAPTIVE_FAST_SPLIT_INTERVAL = 0.1
ADAPTIVE_MIN_SPLIT = 512 * 1024
ADAPTIVE_MAX_SEGMENT_FACTOR = 8
ADAPTIVE_MAX_SEGMENTS = 4096
ADAPTIVE_CONGESTION_WINDOW = 10.0
ADAPTIVE_CONGESTION_THRESHOLD = 3
ADAPTIVE_CONGESTION_COOLDOWN = 15.0
SENSITIVE_HEADERS = ("authorization", "cookie", "proxy-authorization")
RESERVED_NAMES = (
    {"CON", "PRN", "AUX", "NUL"}
    | {"COM%d" % i for i in range(1, 10)}
    | {"LPT%d" % i for i in range(1, 10)}
)
EXIT_OK = 0
EXIT_USAGE = 2
EXIT_NET = 3
EXIT_VERIFY = 4
EXIT_CONFLICT = 5
EXIT_LOCKED = 6
EXIT_INTERRUPTED = 130

_LOG_LOCK = threading.Lock()
_CTX = {}


# ---------------------------------------------------------------------------
# errors


class DownloadError(Exception):
    def __init__(self, code, message, hint=None, exit_code=EXIT_NET):
        super().__init__(message)
        self.code = code
        self.message = message
        self.hint = hint
        self.exit_code = exit_code


class RetryableNet(Exception):
    def __init__(self, message, retry_after=None):
        super().__init__(message)
        self.retry_after = retry_after


class RetryableProbe(Exception):
    def __init__(self, message, retry_after=None):
        super().__init__(message)
        self.retry_after = retry_after


class RangeLost(Exception):
    """The server answered a Range request with a full 200 response."""


class Interrupted(Exception):
    """Raised on SIGINT/SIGTERM after workers have stopped."""


# ---------------------------------------------------------------------------
# small helpers


def _now_iso():
    return datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")


def _setup_stdio():
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass


def _info(args, message):
    if args.quiet:
        return
    with _LOG_LOCK:
        sys.stderr.write("[mtd] " + message + "\n")
        sys.stderr.flush()


def _debug(args, message):
    if not args.verbose or args.quiet:
        return
    with _LOG_LOCK:
        sys.stderr.write("[mtd:debug] " + message + "\n")
        sys.stderr.flush()


def _fmt_size(value):
    if value is None:
        return "?"
    value = float(value)
    units = ("B", "KiB", "MiB", "GiB", "TiB")
    index = 0
    while value >= 1024.0 and index < len(units) - 1:
        value /= 1024.0
        index += 1
    if index == 0:
        return "%d B" % int(value)
    return "%.1f %s" % (value, units[index])


def _fmt_speed(bps):
    if not bps:
        return "0 B/s"
    return _fmt_size(bps) + "/s"


def _fmt_eta(done, total, speed):
    if not total or not speed:
        return "--:--"
    seconds = int(max(0, total - done) / speed)
    if seconds >= 3600:
        return "%d:%02d:%02d" % (seconds // 3600, (seconds % 3600) // 60, seconds % 60)
    return "%02d:%02d" % (seconds // 60, seconds % 60)


def _parse_size(value):
    match = re.match(r"^\s*(\d+)\s*([kmgt]?)(i?b)?\s*$", str(value), re.IGNORECASE)
    if not match:
        raise argparse.ArgumentTypeError(
            "invalid size %r (use bytes, 512K, 2MiB, 1G, ...)" % value
        )
    number = int(match.group(1))
    unit = match.group(2).lower()
    multiplier = {"": 1, "k": 1024, "m": 1024 ** 2, "g": 1024 ** 3, "t": 1024 ** 4}[unit]
    size = number * multiplier
    if size <= 0:
        raise argparse.ArgumentTypeError("size must be positive")
    return size


def _parse_rate(value):
    text = str(value).strip().lower()
    if text in ("0", "none", "off", "unlimited"):
        return 0
    return _parse_size(value)


def _parse_content_length(value):
    try:
        number = int(str(value).strip())
    except (TypeError, ValueError):
        return None
    return number if number >= 0 else None


_RANGE_RE = re.compile(r"^\s*bytes\s+(\d+)-(\d+)/(\d+|\*)\s*$", re.IGNORECASE)
_UNSATISFIED_RE = re.compile(r"^\s*bytes\s+\*/(\d+)\s*$", re.IGNORECASE)


def _parse_content_range(value):
    if not value:
        return None
    match = _RANGE_RE.match(str(value))
    if not match:
        return None
    size = None if match.group(3) == "*" else int(match.group(3))
    return int(match.group(1)), int(match.group(2)), size


def _parse_unsatisfied_total(value):
    if not value:
        return None
    match = _UNSATISFIED_RE.match(str(value))
    return int(match.group(1)) if match else None


def _parse_retry_after(value):
    if not value:
        return None
    text = str(value).strip()
    if text.isdigit():
        return float(min(60, int(text)))
    try:
        moment = parsedate_to_datetime(text)
        if moment.tzinfo is None:
            moment = moment.replace(tzinfo=timezone.utc)
        delta = (moment - datetime.now(timezone.utc)).total_seconds()
        return float(max(0, min(60, delta)))
    except Exception:
        return None


def _retry_after(headers):
    try:
        return _parse_retry_after(headers.get("Retry-After") if headers else None)
    except Exception:
        return None


def _status(resp):
    return getattr(resp, "status", None) or resp.getcode()


def _safe_close(resp):
    try:
        resp.close()
    except Exception:
        pass


def _read_json(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, ValueError):
        return None


def _atomic_write_json(path, data):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as handle:
        json.dump(data, handle, ensure_ascii=False)
        handle.flush()
        os.fsync(handle.fileno())
    last = None
    for attempt in range(3):
        try:
            os.replace(tmp, path)
            return
        except OSError as exc:
            last = exc
            if attempt < 2:
                time.sleep(0.05)
    raise last


def _remove_if_exists(path):
    try:
        if os.path.exists(path):
            os.remove(path)
    except OSError:
        pass


def _sha256_file(path):
    digest = hashlib.sha256()
    try:
        with open(path, "rb") as handle:
            while True:
                block = handle.read(HASH_BLOCK)
                if not block:
                    break
                digest.update(block)
    except OSError as exc:
        raise DownloadError("io_error", "could not hash %s: %s" % (path, exc), exit_code=EXIT_NET)
    return digest.hexdigest()


def _process_alive(pid):
    if not isinstance(pid, int) or pid <= 0:
        return False
    if pid == os.getpid():
        return True
    if os.name == "nt":
        try:
            import ctypes

            kernel32 = ctypes.windll.kernel32
            synchronize = 0x00100000
            handle = kernel32.OpenProcess(synchronize, False, pid)
            if not handle:
                # ERROR_ACCESS_DENIED (5) means the process exists but is protected.
                return kernel32.GetLastError() == 5
            try:
                return kernel32.WaitForSingleObject(handle, 0) == 0x102  # WAIT_TIMEOUT
            finally:
                kernel32.CloseHandle(handle)
        except Exception:
            return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


# ---------------------------------------------------------------------------
# URL, headers, opener


def _normalize_url(raw):
    text = str(raw).strip()
    parts = urllib.parse.urlsplit(text)
    scheme = parts.scheme.lower()
    if scheme not in ("http", "https") or not parts.netloc:
        raise DownloadError(
            "bad_url",
            "invalid or unsupported URL: %s" % text,
            hint="only http:// and https:// URLs are supported",
            exit_code=EXIT_USAGE,
        )
    try:
        port = parts.port
    except ValueError:
        raise DownloadError("bad_url", "invalid port in URL: %s" % text, exit_code=EXIT_USAGE)
    extra = {}
    if parts.username is not None:
        user = urllib.parse.unquote(parts.username or "")
        password = urllib.parse.unquote(parts.password or "")
        token = base64.b64encode(("%s:%s" % (user, password)).encode("utf-8")).decode("ascii")
        extra["Authorization"] = "Basic " + token
    host = (parts.hostname or "").lower()
    if not host:
        raise DownloadError("bad_url", "URL has no host: %s" % text, exit_code=EXIT_USAGE)
    if ":" in host and not host.startswith("["):
        host = "[%s]" % host
    netloc = host if port is None else "%s:%d" % (host, port)
    path = parts.path or "/"
    normalized = urllib.parse.urlunsplit((scheme, netloc, path, parts.query, parts.fragment))
    return normalized, extra


def _build_headers(args, extra):
    headers = {
        "User-Agent": args.user_agent or DEFAULT_UA,
        "Accept": "*/*",
        "Accept-Encoding": "identity",
    }
    headers.update(extra)
    for raw in args.header:
        if ":" not in raw:
            raise DownloadError(
                "usage",
                "invalid header %r (expected 'Name: value')" % raw,
                exit_code=EXIT_USAGE,
            )
        name, value = raw.split(":", 1)
        name = name.strip()
        value = value.strip()
        if not name:
            raise DownloadError("usage", "empty header name in %r" % raw, exit_code=EXIT_USAGE)
        try:
            name.encode("latin-1")
            value.encode("latin-1")
        except UnicodeEncodeError:
            raise DownloadError(
                "usage",
                "header %r contains non-Latin-1 characters" % name,
                hint="HTTP headers must be Latin-1; percent-encode or use cookies",
                exit_code=EXIT_USAGE,
            )
        headers[name] = value
    if args.referer:
        headers["Referer"] = args.referer
    return headers


def _url_origin(url):
    """Return a comparable (scheme, host, port) origin, or None."""
    try:
        parts = urllib.parse.urlsplit(url)
        scheme = parts.scheme.lower()
        host = (parts.hostname or "").lower()
        port = parts.port
    except ValueError:
        return None
    if port is None:
        port = 443 if scheme == "https" else 80
    return scheme, host, port


class SafeRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Follow redirects but never forward credentials to another origin."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        new = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new is None:
            return None
        old_origin = _url_origin(req.full_url)
        new_origin = _url_origin(newurl)
        if old_origin is not None and new_origin is not None and old_origin != new_origin:
            for name in list(new.headers.keys()):
                if name.lower() in SENSITIVE_HEADERS:
                    del new.headers[name]
        if req.full_url.lower().startswith("https://") and newurl.lower().startswith("http://"):
            with _LOG_LOCK:
                sys.stderr.write("[mtd] warning: redirect downgraded HTTPS to HTTP: %s\n" % newurl)
                sys.stderr.flush()
        return new


def _build_opener(args):
    handlers = [SafeRedirectHandler()]
    if args.insecure:
        context = ssl.create_default_context()
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE
        handlers.append(urllib.request.HTTPSHandler(context=context))
    return urllib.request.build_opener(*handlers)


def _http_error_detail(exc):
    reason = getattr(exc, "reason", None) or getattr(exc, "msg", None) or ""
    detail = ("HTTP %s %s" % (getattr(exc, "code", "?"), reason)).strip()
    body = ""
    try:
        raw = exc.read(4096)
        if raw:
            body = re.sub(r"\s+", " ", raw.decode("utf-8", "replace")).strip()[:300]
    except Exception:
        pass
    return detail + (": " + body if body else "")


def _hint_for_status(status):
    if status == 401:
        return "authentication required; pass -H 'Cookie: ...' / 'Authorization: ...' or use an authenticated flow"
    if status == 403:
        return "forbidden; try --referer or extra -H headers, or refresh the URL"
    if status in (404, 410):
        return "resource not found or expired; verify the URL"
    if status == 451:
        return "unavailable for legal reasons"
    if status == 429:
        return "rate limited; wait and retry"
    if 500 <= status < 600:
        return "server error; retry later"
    return None


def _classify_http_error(exc):
    status = getattr(exc, "code", 0)
    retry_after = _retry_after(getattr(exc, "headers", None))
    if status in (408, 429) or 500 <= status < 600:
        return RetryableNet(_http_error_detail(exc), retry_after=retry_after)
    if status == 416:
        return DownloadError(
            "range_rejected",
            _http_error_detail(exc),
            hint="the server rejected the requested byte range; rerun with --clean or --overwrite",
            exit_code=EXIT_NET,
        )
    return DownloadError(
        "http_error",
        _http_error_detail(exc),
        hint=_hint_for_status(status),
        exit_code=EXIT_NET,
    )


def _http_open(opener, request, timeout):
    try:
        return opener.open(request, timeout=timeout)
    except urllib.error.HTTPError:
        raise
    except urllib.error.URLError as exc:
        reason = exc.reason
        if isinstance(reason, (ssl.SSLError, ssl.CertificateError)):
            raise DownloadError(
                "tls_error",
                "TLS verification failed: %s" % reason,
                hint="pass --insecure only if you trust this host",
                exit_code=EXIT_NET,
            )
        if isinstance(reason, socket.timeout):
            raise RetryableNet("timeout")
        raise RetryableNet(str(reason))
    except (socket.timeout, TimeoutError):
        raise RetryableNet("timeout")
    except (http.client.HTTPException, OSError) as exc:
        raise RetryableNet(str(exc) or exc.__class__.__name__)


# ---------------------------------------------------------------------------
# probe


class Probe:
    __slots__ = (
        "final_url",
        "total_size",
        "supports_range",
        "etag",
        "last_modified",
        "content_disposition",
        "content_type",
    )

    def __init__(self, final_url, total_size, supports_range, etag, last_modified,
                 content_disposition, content_type):
        self.final_url = final_url
        self.total_size = total_size
        self.supports_range = supports_range
        self.etag = etag
        self.last_modified = last_modified
        self.content_disposition = content_disposition
        self.content_type = content_type


def _probe_once(opener, url, headers, args):
    final_url = url
    head_total = None
    etag = None
    last_modified = None
    content_disposition = None
    content_type = None
    head_ok = False

    try:
        response = _http_open(
            opener,
            urllib.request.Request(url, headers=headers, method="HEAD"),
            args.timeout,
        )
    except urllib.error.HTTPError as exc:
        if exc.code in (400, 403, 405, 406, 501):
            head_ok = False
        elif exc.code in (408, 429) or 500 <= exc.code < 600:
            raise RetryableProbe(_http_error_detail(exc), _retry_after(exc.headers))
        else:
            raise _classify_http_error(exc)
    else:
        try:
            final_url = response.geturl() or url
            header_map = response.headers
            head_total = _parse_content_length(header_map.get("Content-Length"))
            etag = header_map.get("ETag")
            last_modified = header_map.get("Last-Modified")
            content_disposition = header_map.get("Content-Disposition")
            content_type = header_map.get("Content-Type")
            head_ok = True
        finally:
            _safe_close(response)

    range_headers = dict(headers)
    range_headers["Range"] = "bytes=0-0"
    try:
        response = _http_open(
            opener,
            urllib.request.Request(url, headers=range_headers),
            args.timeout,
        )
    except urllib.error.HTTPError as exc:
        if exc.code == 416:
            total = _parse_unsatisfied_total(exc.headers.get("Content-Range") if exc.headers else None)
            if total is None:
                total = head_total
            return Probe(final_url, total, False, etag, last_modified,
                         content_disposition, content_type)
        if head_ok and exc.code in (400, 403, 405, 406):
            _debug(args, "range probe rejected with HTTP %s; using single stream" % exc.code)
            return Probe(final_url, head_total, False, etag, last_modified,
                         content_disposition, content_type)
        if exc.code in (408, 429) or 500 <= exc.code < 600:
            raise RetryableProbe(_http_error_detail(exc), _retry_after(exc.headers))
        raise _classify_http_error(exc)

    supports_range = False
    total = head_total
    try:
        status = _status(response)
        header_map = response.headers
        if header_map.get("Content-Disposition"):
            content_disposition = header_map.get("Content-Disposition")
        if header_map.get("ETag"):
            etag = header_map.get("ETag")
        if header_map.get("Last-Modified"):
            last_modified = header_map.get("Last-Modified")
        if header_map.get("Content-Type"):
            content_type = header_map.get("Content-Type")
        final_url = response.geturl() or final_url
        if status == 206:
            parsed = _parse_content_range(header_map.get("Content-Range"))
            if parsed is not None and parsed[0] == 0 and parsed[2] is not None and parsed[2] > 0:
                supports_range = True
                total = parsed[2]
            else:
                total = parsed[2] if parsed is not None and parsed[2] is not None else head_total
                supports_range = False
        elif status == 200:
            supports_range = False
            content_length = _parse_content_length(header_map.get("Content-Length"))
            total = content_length if content_length is not None else head_total
        else:
            supports_range = False
    finally:
        try:
            response.read(1)
        except Exception:
            pass
        _safe_close(response)

    return Probe(final_url, total, supports_range, etag, last_modified,
                 content_disposition, content_type)


def _probe_url(opener, url, headers, args):
    last = None
    for attempt in range(3):
        try:
            return _probe_once(opener, url, headers, args)
        except (RetryableProbe, RetryableNet) as exc:
            last = exc
            if attempt >= 2:
                break
            delay = min(10.0, 0.5 * (2 ** attempt))
            retry_after = getattr(exc, "retry_after", None)
            if retry_after is not None:
                delay = max(delay, min(60.0, float(retry_after)))
            _info(args, "probe retry %d/2 in %.1fs (%s)" % (attempt + 1, delay, exc))
            time.sleep(delay)
    raise DownloadError(
        "probe_failed",
        "could not reach %s: %s" % (url, last),
        hint="check the URL, network, proxy, or pass -H request headers",
        exit_code=EXIT_NET,
    )


# ---------------------------------------------------------------------------
# filenames and paths


def _filename_from_disposition(value):
    if not value:
        return None
    match = re.search(r"filename\*\s*=\s*([^;]+)", value, re.IGNORECASE)
    if match:
        token = match.group(1).strip().strip('"')
        pieces = token.split("'", 2)
        try:
            if len(pieces) == 3:
                charset = pieces[0] or "utf-8"
                name = urllib.parse.unquote(pieces[2], encoding=charset, errors="replace")
            else:
                name = urllib.parse.unquote(token)
        except (LookupError, ValueError):
            name = urllib.parse.unquote(token)
        if name:
            return name
    match = re.search(r'filename\s*=\s*"((?:[^"\\]|\\.)*)"', value, re.IGNORECASE)
    if match:
        return match.group(1).replace('\\"', '"')
    match = re.search(r"filename\s*=\s*([^;]+)", value, re.IGNORECASE)
    if match:
        return match.group(1).strip().strip('"')
    return None


def _sanitize_filename(name):
    name = str(name or "").replace("\\", "/")
    name = name.split("/")[-1]
    name = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "_", name).strip()
    name = name.rstrip(" .")
    if not name or name in (".", ".."):
        name = "download"
    stem = os.path.splitext(name)[0].upper()
    if stem in RESERVED_NAMES:
        name = "_" + name
    if len(name) > 150:
        root, extension = os.path.splitext(name)
        extension = extension[:16]
        name = root[: 150 - len(extension)] + extension
    return name or "download"


def _derive_filename(probe):
    disposition_name = _filename_from_disposition(probe.content_disposition)
    if disposition_name:
        return _sanitize_filename(disposition_name)
    path = urllib.parse.urlsplit(probe.final_url or "").path
    basename = urllib.parse.unquote(os.path.basename(path.rstrip("/"))) if path else ""
    return _sanitize_filename(basename or "download")


def _derive_url_filename(url):
    path = urllib.parse.urlsplit(url).path
    basename = urllib.parse.unquote(os.path.basename(path.rstrip("/"))) if path else ""
    return _sanitize_filename(basename or "download")


def _resolve_output_path(args, probe):
    name = _derive_filename(probe)
    if args.output:
        out = os.path.expanduser(args.output)
        if os.path.isdir(out) or out.endswith(("/", os.sep)):
            out = os.path.join(out, name)
    elif args.dir:
        out = os.path.join(os.path.expanduser(args.dir), name)
    else:
        out = os.path.join(os.getcwd(), name)
    return os.path.abspath(out)


def _resolve_clean_path(args):
    name = _derive_url_filename(args.url)
    if args.output:
        out = os.path.expanduser(args.output)
        if os.path.isdir(out) or out.endswith(("/", os.sep)):
            out = os.path.join(out, name)
    elif args.dir:
        out = os.path.join(os.path.expanduser(args.dir), name)
    else:
        out = os.path.join(os.getcwd(), name)
    return os.path.abspath(out)


# ---------------------------------------------------------------------------
# lock


class Lock:
    def __init__(self, path, enabled):
        self.path = path
        self.enabled = enabled
        self.acquired = False

    def acquire(self):
        if not self.enabled:
            return
        for _ in range(3):
            try:
                descriptor = os.open(self.path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            except FileExistsError:
                info = _read_json(self.path)
                pid = info.get("pid") if isinstance(info, dict) else None
                if isinstance(pid, int) and pid != os.getpid() and _process_alive(pid):
                    raise DownloadError(
                        "locked",
                        "another download (PID %d) holds %s" % (pid, self.path),
                        hint="wait for it to finish or pass --no-lock",
                        exit_code=EXIT_LOCKED,
                    )
                try:
                    os.remove(self.path)
                except OSError:
                    pass
                continue
            else:
                with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
                    json.dump({"pid": os.getpid(), "started": _now_iso()}, handle)
                self.acquired = True
                return
        raise DownloadError(
            "locked",
            "could not acquire lock %s" % self.path,
            hint="remove the lock file manually after confirming no download is running",
            exit_code=EXIT_LOCKED,
        )

    def touch(self):
        if self.acquired:
            try:
                os.utime(self.path, None)
            except OSError:
                pass

    def release(self):
        if not self.acquired:
            return
        self.acquired = False
        info = _read_json(self.path)
        if isinstance(info, dict):
            pid = info.get("pid")
            if isinstance(pid, int) and pid != os.getpid():
                return
        _remove_if_exists(self.path)


# ---------------------------------------------------------------------------
# state, segments, progress


def _make_segments(total, count):
    count = max(1, min(int(count), int(total)))
    base, remainder = divmod(int(total), count)
    segments = []
    position = 0
    for index in range(count):
        size = base + (1 if index < remainder else 0)
        segments.append({"start": position, "end": position + size, "done": 0})
        position += size
    return segments


def _segments_valid(segments, total):
    if not isinstance(segments, list) or not segments:
        return False
    position = 0
    for segment in segments:
        if not isinstance(segment, dict):
            return False
        start = segment.get("start")
        end = segment.get("end")
        done = segment.get("done", 0)
        if not all(isinstance(value, int) for value in (start, end, done)):
            return False
        if start != position or end <= start or done < 0 or done > end - start:
            return False
        position = end
    return position == total


def _new_state(mode, url, probe, out, total, connections, segments):
    return {
        "version": 1,
        "mode": mode,
        "url": url,
        "final_url": probe.final_url,
        "path": out,
        "total_size": total,
        "etag": probe.etag,
        "last_modified": probe.last_modified,
        "supports_range": probe.supports_range,
        "connections": connections,
        "segments": segments,
        "created_at": _now_iso(),
        "updated_at": _now_iso(),
    }


def _state_compatible(state, probe, part, out):
    if not isinstance(state, dict):
        return False
    if state.get("version") != 1 or state.get("mode") != "multi":
        return False
    total = probe.total_size
    if total is None or total <= 0 or state.get("total_size") != total:
        return False
    if not probe.supports_range:
        return False
    stored_path = state.get("path")
    if stored_path and os.path.abspath(stored_path) != os.path.abspath(out):
        return False
    try:
        if os.path.getsize(part) != total:
            return False
    except OSError:
        return False
    if not _segments_valid(state.get("segments"), total):
        return False
    old_etag = state.get("etag")
    new_etag = probe.etag
    if old_etag and new_etag:
        if not old_etag.strip().startswith("W/") and not new_etag.strip().startswith("W/") \
                and old_etag != new_etag:
            return False
    else:
        old_modified = state.get("last_modified")
        new_modified = probe.last_modified
        if old_modified and new_modified and old_modified != new_modified:
            return False
    return True


def _effective_connections(total, args, probe):
    if total is None or total <= 0 or not probe.supports_range or args.no_range:
        return 0
    return max(1, min(int(args.connections), int(total) // int(args.min_chunk_size)))


def _initial_segment_count(args, effective):
    """IDM-style adaptive mode starts with half the cap and ramps up."""
    effective = max(1, int(effective))
    if getattr(args, "adaptive", False) and effective > 1:
        return max(1, effective // 2)
    return effective


def _check_disk(parent, needed):
    if needed is None:
        return
    try:
        free = shutil.disk_usage(parent).free
    except OSError:
        return
    if free < needed + 16 * 1024 * 1024:
        raise DownloadError(
            "disk_space",
            "not enough free space in %s: need %s, have %s"
            % (parent, _fmt_size(needed), _fmt_size(free)),
            hint="free disk space or choose another -d directory",
            exit_code=EXIT_NET,
        )


class Seg:
    __slots__ = ("start", "end", "done", "split_event")

    def __init__(self, start, end, done=0):
        self.start = start
        self.end = end
        self.done = done
        self.split_event = threading.Event()


class Progress:
    def __init__(self, total, initial=0):
        self.total = total
        self.done = initial
        self._lock = threading.Lock()
        self._samples = [(time.time(), initial)]

    def add(self, count):
        with self._lock:
            self.done += count
            now = time.time()
            if now - self._samples[-1][0] >= 0.25:
                self._samples.append((now, self.done))
                if len(self._samples) > 15:
                    self._samples.pop(0)

    def reset(self, value=0):
        with self._lock:
            self.done = value
            self._samples = [(time.time(), value)]

    def set_total(self, total):
        with self._lock:
            self.total = total

    def snapshot(self):
        with self._lock:
            return self.done, self.total

    def speed(self):
        with self._lock:
            if len(self._samples) >= 2:
                first_time, first_done = self._samples[0]
                last_time, last_done = self._samples[-1]
                elapsed = last_time - first_time
                if elapsed > 0:
                    return max(0.0, (last_done - first_done) / elapsed)
            return 0.0


class RateLimiter:
    """Process-wide token bucket shared by all workers (``--limit-rate``)."""

    def __init__(self, rate, stop):
        self.rate = max(0, int(rate or 0))
        self.stop = stop
        self.burst = float(min(self.rate, 1024 * 1024)) if self.rate else 0.0
        self._tokens = self.burst
        self._updated = time.monotonic()
        self._lock = threading.Lock()

    def throttle(self, amount):
        if not self.rate or amount <= 0:
            return
        remaining = float(amount)
        while remaining > 0:
            with self._lock:
                now = time.monotonic()
                self._tokens = min(self.burst, self._tokens + (now - self._updated) * self.rate)
                self._updated = now
                take = min(remaining, self._tokens)
                self._tokens -= take
                remaining -= take
            if remaining > 0:
                if self.stop.wait(min(0.25, remaining / self.rate)):
                    return


class Reporter:
    def __init__(self, args, progress, checkpoint, tty):
        self.args = args
        self.progress = progress
        self.checkpoint = checkpoint
        self.enabled = (not args.quiet) and args.progress != "never"
        self.tty = bool(tty)
        self.interval = 0.5 if self.tty else 2.0
        if args.progress == "always" and not self.tty:
            self.interval = 1.0
        self.error = None
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._last_print = 0.0

    def start(self):
        self._thread.start()

    def stop(self):
        self._stop.set()
        self._thread.join(timeout=10)
        try:
            self.checkpoint()
        except Exception as exc:  # pragma: no cover - disk failures are reported elsewhere
            self.error = exc
        if self.enabled:
            self._render(final=True)

    def _run(self):
        last_state = 0.0
        self._last_print = time.time()
        while not self._stop.wait(0.2):
            now = time.time()
            if now - last_state >= 0.5:
                try:
                    self.checkpoint()
                except Exception as exc:
                    self.error = exc
                last_state = now
            if self.enabled and now - self._last_print >= self.interval:
                self._render()
                self._last_print = now

    def _render(self, final=False):
        done, total = self.progress.snapshot()
        speed = self.progress.speed()
        pieces = []
        if total:
            pieces.append("%5.1f%%" % (100.0 * done / total))
        pieces.append(_fmt_size(done) + ("/" + _fmt_size(total) if total else ""))
        pieces.append(_fmt_speed(speed))
        if total and speed and done < total:
            pieces.append("ETA " + _fmt_eta(done, total, speed))
        line = "  " + "  ".join(pieces)
        try:
            if self.tty and not final:
                sys.stderr.write("\r" + line + "   ")
            else:
                sys.stderr.write(line + "\n")
            sys.stderr.flush()
        except Exception:
            pass


# ---------------------------------------------------------------------------
# transfer


class TransferManager:
    """Run segment workers and optionally split lagging segments (IDM-style).

    A split is requested by the monitor through ``Seg.split_event``. The worker
    owning that segment performs the split at its next block boundary: it keeps
    the first half of its remaining range and a new worker takes the second half.
    ``self.cond`` protects the segment list, so state snapshots always describe a
    valid contiguous partition.
    """

    def __init__(self, args, segments, max_workers, adaptive, stop, interrupted,
                 opener, url, headers, part, if_range, progress, limiter=None):
        self.args = args
        self.segments = list(segments)
        self.max_workers = max(1, int(max_workers))
        self.adaptive = bool(adaptive)
        self.stop = stop
        self.interrupted = interrupted
        self.opener = opener
        self.url = url
        self.headers = headers
        self.part = part
        self.if_range = if_range
        self.progress = progress
        self.cond = threading.Condition(threading.RLock())
        self.pending = []
        self.active = 0
        self.active_ids = set()
        self.errors = []
        self.last_split = 0.0
        self.congestion_until = 0.0
        self.retry_events = []
        self.last_reduce = 0.0
        self.samples = []
        self.threads = []
        self.limiter = limiter
        self.limit = self.max_workers
        self.max_segments = min(
            ADAPTIVE_MAX_SEGMENTS,
            max(16, self.max_workers * ADAPTIVE_MAX_SEGMENT_FACTOR),
        )

    def start(self):
        with self.cond:
            self.pending = [segment for segment in self.segments
                            if segment.done < segment.end - segment.start]
        self._pump()
        while True:
            with self.cond:
                if self.active == 0 and not self.pending:
                    break
                self.cond.wait(0.2)
            self._tick()

        if self.errors:
            first = self.errors[0]
            if isinstance(first, RangeLost):
                raise DownloadError(
                    "range_lost",
                    "server stopped honoring Range requests: %s" % first,
                    hint="partial state kept; rerun to restart this download as a single stream",
                    exit_code=EXIT_NET,
                )
            raise first
        if self.interrupted.is_set():
            raise Interrupted()
        with self.cond:
            segments = sorted(self.segments, key=lambda item: item.start)
        for segment in segments:
            if segment.done != segment.end - segment.start:
                raise DownloadError(
                    "io_error",
                    "segment %d-%d incomplete after transfer" % (segment.start, segment.end),
                    hint="rerun to resume",
                    exit_code=EXIT_NET,
                )

    def _pump(self):
        starts = []
        with self.cond:
            while (not self.stop.is_set()) and self.active < self.limit and self.pending:
                segment = self.pending.pop(0)
                if segment.done >= segment.end - segment.start:
                    continue
                self.active += 1
                self.active_ids.add(id(segment))
                starts.append(segment)
        for segment in starts:
            self._start_thread(segment)

    def _start_thread(self, segment):
        thread = threading.Thread(target=self._run, args=(segment,), daemon=True)
        self.threads.append(thread)
        try:
            thread.start()
        except RuntimeError as exc:
            with self.cond:
                self.active -= 1
                self.active_ids.discard(id(segment))
                self.errors.append(DownloadError("io_error", "could not start worker: %s" % exc))
            self.stop.set()

    def _run(self, segment):
        try:
            _download_segment(segment, self.args, self.opener, self.url, self.headers,
                              self.part, self.if_range, self.progress, self.stop,
                              self, self.limiter)
        except BaseException as exc:  # noqa: BLE001 - forwarded to the main thread
            with self.cond:
                self.errors.append(exc)
            self.stop.set()
        finally:
            with self.cond:
                self.active -= 1
                self.active_ids.discard(id(segment))
                self.cond.notify_all()
            self._pump()

    def _tick(self):
        if self.stop.is_set() or self.interrupted.is_set():
            return
        now = time.monotonic()
        self._record_rates(now)
        if not self.adaptive:
            return
        with self.cond:
            if now < self.congestion_until:
                return
            if self.active >= self.limit:
                return
            if len(self.segments) >= self.max_segments:
                return
            has_pending = bool(self.pending)
        if has_pending:
            self._pump()
            return
        if self._fast_ramp():
            self._burst_split()
            return
        interval = ADAPTIVE_SPLIT_INTERVAL
        if now - self.last_split < interval:
            return
        target = self._pick_split_target()
        if target is not None:
            target.split_event.set()
            self.last_split = now

    def _burst_split(self):
        """On a very fast link, ask several active segments to split at once."""
        now = time.monotonic()
        with self.cond:
            budget = self.limit - self.active
            if budget <= 0 or len(self.segments) >= self.max_segments:
                return
            candidates = [
                segment for segment in self.segments
                if id(segment) in self.active_ids
                and not segment.split_event.is_set()
                and (segment.end - segment.start - segment.done) >= 2 * ADAPTIVE_MIN_SPLIT
            ][:budget]
        for segment in candidates:
            segment.split_event.set()
        if candidates:
            self.last_split = now

    def _record_rates(self, now):
        with self.cond:
            active = {id(segment): segment.done for segment in self.segments
                      if id(segment) in self.active_ids}
        if not active:
            self.samples = []
            return
        if not self.samples or now - self.samples[-1][0] >= 0.2:
            self.samples.append((now, active))
            cutoff = now - 2.0
            while len(self.samples) > 2 and self.samples[0][0] < cutoff:
                self.samples.pop(0)

    def _rates(self):
        if len(self.samples) < 2:
            return {}
        first_time, first_done = self.samples[0]
        last_time, last_done = self.samples[-1]
        elapsed = last_time - first_time
        if elapsed <= 0:
            return {}
        rates = {}
        for segment_id, done in last_done.items():
            if segment_id in first_done:
                rates[segment_id] = max(0.0, (done - first_done[segment_id]) / elapsed)
        return rates

    def _fast_ramp(self):
        done, total = self.progress.snapshot()
        speed = self.progress.speed()
        if not total or not speed:
            return False
        return (total - done) / speed < 3.0

    def _pick_split_target(self):
        with self.cond:
            candidates = [
                segment for segment in self.segments
                if id(segment) in self.active_ids
                and not segment.split_event.is_set()
                and (segment.end - segment.start - segment.done) >= 2 * ADAPTIVE_MIN_SPLIT
            ]
        if not candidates:
            return None
        rates = self._rates()
        measured = [segment for segment in candidates if id(segment) in rates]
        if measured:
            return min(measured, key=lambda item: (
                rates[id(item)],
                -(item.end - item.start - item.done),
            ))
        return max(candidates, key=lambda item: item.end - item.start - item.done)

    def maybe_split(self, segment, position):
        if not self.adaptive or self.stop.is_set():
            return
        now = time.monotonic()
        with self.cond:
            if now < self.congestion_until:
                return
            remaining = segment.end - position
            if remaining < 2 * ADAPTIVE_MIN_SPLIT:
                return
            if self.active >= self.limit or len(self.segments) >= self.max_segments:
                return
            old_end = segment.end
            middle = position + remaining // 2
            if middle <= position or middle >= old_end:
                return
            segment.end = middle
            new_segment = Seg(middle, old_end, 0)
            self.segments.append(new_segment)
            self.active += 1
            self.active_ids.add(id(new_segment))
        rate = self._rates().get(id(segment))
        _debug(self.args, "adaptive split %d-%d -> %d-%d + %d-%d (rate=%s B/s)"
               % (segment.start, old_end, segment.start, middle, middle, old_end,
                  "?" if rate is None else "%d" % rate))
        thread = threading.Thread(target=self._run, args=(new_segment,), daemon=True)
        self.threads.append(thread)
        thread.start()

    def note_retryable(self, exc):
        if not self.adaptive:
            return
        now = time.monotonic()
        reduced = None
        with self.cond:
            self.retry_events.append(now)
            cutoff = now - ADAPTIVE_CONGESTION_WINDOW
            while self.retry_events and self.retry_events[0] < cutoff:
                self.retry_events.pop(0)
            if (now >= self.last_reduce + 3.0
                    and len(self.retry_events) >= ADAPTIVE_CONGESTION_THRESHOLD):
                new_limit = max(1, self.limit - 1)
                if new_limit < self.limit:
                    self.limit = new_limit
                    self.last_reduce = now
                    self.congestion_until = now + ADAPTIVE_CONGESTION_COOLDOWN
                    self.retry_events.clear()
                    reduced = new_limit
        if reduced is not None:
            _info(self.args, "congestion detected; lowering adaptive connection cap to %d "
                             "(retryable error: %s)" % (reduced, exc))

    def snapshot(self):
        with self.cond:
            return [
                {"start": segment.start, "end": segment.end, "done": segment.done}
                for segment in sorted(self.segments, key=lambda item: item.start)
            ]


def _open_range(opener, url, headers, start, end, timeout, if_range):
    request_headers = dict(headers)
    request_headers["Range"] = "bytes=%d-%d" % (start, end)
    if if_range:
        request_headers["If-Range"] = if_range
    request = urllib.request.Request(url, headers=request_headers)
    try:
        response = _http_open(opener, request, timeout)
    except urllib.error.HTTPError as exc:
        if exc.code == 200:
            _safe_close(exc)
            raise RangeLost("server ignored the Range header")
        raise _classify_http_error(exc)
    status = _status(response)
    if status == 200:
        _safe_close(response)
        raise RangeLost("server ignored the Range header")
    if status != 206:
        _safe_close(response)
        raise RetryableNet("unexpected HTTP %s for a range request" % status)
    parsed = _parse_content_range(response.headers.get("Content-Range"))
    if parsed is None or parsed[0] != start:
        value = response.headers.get("Content-Range")
        _safe_close(response)
        raise RetryableNet("invalid Content-Range %r" % value)
    return response


def _download_segment(seg, args, opener, url, headers, part, if_range, progress, stop,
                      manager=None, limiter=None):
    attempt = 0
    with open(part, "r+b", buffering=0) as handle:
        position = seg.start + seg.done
        while position < seg.end:
            if stop.is_set():
                return
            if manager is not None and seg.split_event.is_set():
                seg.split_event.clear()
                manager.maybe_split(seg, position)
                if stop.is_set() or position >= seg.end:
                    return
            attempt_start = position
            try:
                response = _open_range(
                    opener, url, headers, position, seg.end - 1, args.timeout, if_range
                )
                try:
                    while position < seg.end:
                        if stop.is_set():
                            return
                        if manager is not None and seg.split_event.is_set():
                            seg.split_event.clear()
                            manager.maybe_split(seg, position)
                            if stop.is_set() or position >= seg.end:
                                return
                        try:
                            data = response.read(min(BLOCK, seg.end - position))
                        except (http.client.HTTPException, OSError) as exc:
                            raise RetryableNet("read failed: %s" % exc)
                        if not data:
                            break
                        if limiter is not None:
                            limiter.throttle(len(data))
                        handle.seek(position)
                        written = 0
                        while written < len(data):
                            written += handle.write(data[written:])
                        position += len(data)
                        seg.done = position - seg.start
                        progress.add(len(data))
                finally:
                    _safe_close(response)
                if stop.is_set():
                    return
                if position >= seg.end:
                    return
                raise RetryableNet("connection closed before the segment completed")
            except RangeLost:
                raise
            except RetryableNet as exc:
                if stop.is_set():
                    return
                if manager is not None:
                    manager.note_retryable(exc)
                if position > attempt_start:
                    attempt = 0
                attempt += 1
                if attempt > args.retries:
                    raise DownloadError(
                        "http_error",
                        "segment %d-%d failed after %d retries: %s"
                        % (seg.start, seg.end, args.retries, exc),
                        hint="the server or network may be unstable; rerun to resume",
                        exit_code=EXIT_NET,
                    )
                delay = min(30.0, 0.5 * (2 ** (attempt - 1))) + random.uniform(0, 0.25)
                if exc.retry_after is not None:
                    delay = max(delay, min(60.0, float(exc.retry_after)))
                _debug(args, "segment %d retry %d/%d in %.1fs (%s)"
                       % (seg.start, attempt, args.retries, delay, exc))
                if stop.wait(delay):
                    return
            except DownloadError:
                raise
            except OSError as exc:
                raise DownloadError(
                    "io_error",
                    "write failed for segment %d: %s" % (seg.start, exc),
                    hint="check free disk space and permissions",
                    exit_code=EXIT_NET,
                )


def _download_single(args, opener, url, headers, part, probe, progress, stop,
                     limiter=None):
    attempt = 0
    total_hint = probe.total_size
    while True:
        if stop.is_set():
            raise Interrupted()
        try:
            progress.reset(0)
            with open(part, "wb") as handle:
                response = _http_open(opener, urllib.request.Request(url, headers=headers), args.timeout)
                try:
                    status = _status(response)
                    if status not in (200, 206):
                        raise RetryableNet("unexpected HTTP %s" % status)
                    content_length = _parse_content_length(response.headers.get("Content-Length"))
                    total = content_length if content_length is not None else total_hint
                    progress.set_total(total)
                    while not stop.is_set():
                        try:
                            data = response.read(BLOCK)
                        except (http.client.HTTPException, OSError) as exc:
                            raise RetryableNet("read failed: %s" % exc)
                        if not data:
                            break
                        if limiter is not None:
                            limiter.throttle(len(data))
                        try:
                            handle.write(data)
                        except OSError as exc:
                            raise DownloadError(
                                "io_error",
                                "write failed: %s" % exc,
                                hint="check free disk space and permissions",
                                exit_code=EXIT_NET,
                            )
                        progress.add(len(data))
                    if stop.is_set():
                        raise Interrupted()
                    if total is not None and progress.done < total:
                        raise RetryableNet("connection closed before the body completed")
                finally:
                    _safe_close(response)
            return
        except Interrupted:
            raise
        except DownloadError:
            raise
        except RetryableNet as exc:
            attempt += 1
            if attempt > args.retries:
                code = "timeout" if "timeout" in str(exc).lower() else "http_error"
                raise DownloadError(
                    code,
                    "download failed after %d retries: %s" % (args.retries, exc),
                    hint="retry later; single-stream downloads cannot resume",
                    exit_code=EXIT_NET,
                )
            delay = min(30.0, 0.5 * (2 ** (attempt - 1))) + random.uniform(0, 0.25)
            if exc.retry_after is not None:
                delay = max(delay, min(60.0, float(exc.retry_after)))
            _info(args, "retry %d/%d in %.1fs (%s)" % (attempt, args.retries, delay, exc))
            if stop.wait(delay):
                raise Interrupted()


def _finalize(args, part, out, state, state_path, lock, progress, expected_total):
    if expected_total is not None:
        try:
            size = os.path.getsize(part)
        except OSError as exc:
            raise DownloadError("io_error", "could not stat partial file: %s" % exc, exit_code=EXIT_NET)
        if size != expected_total:
            state["verification_failed"] = True
            try:
                _atomic_write_json(state_path, state)
            except OSError:
                pass
            raise DownloadError(
                "size_mismatch",
                "size mismatch: expected %d bytes, got %d bytes" % (expected_total, size),
                hint="partial file kept; rerun to resume",
                exit_code=EXIT_VERIFY,
            )

    sha = None
    if (not args.no_hash) or args.sha256:
        _info(args, "verifying SHA-256 ...")
        sha = _sha256_file(part)
    if args.sha256 and (sha or "").lower() != args.sha256:
        state["verification_failed"] = True
        try:
            _atomic_write_json(state_path, state)
        except OSError:
            pass
        raise DownloadError(
            "verification_failed",
            "SHA-256 mismatch: expected %s, got %s" % (args.sha256, sha),
            hint="partial file kept; pass --overwrite to download it again",
            exit_code=EXIT_VERIFY,
        )

    try:
        with open(part, "rb+") as handle:
            os.fsync(handle.fileno())
    except OSError:
        pass
    try:
        os.replace(part, out)
    except OSError as exc:
        raise DownloadError(
            "io_error",
            "could not move partial file to final path: %s" % exc,
            hint="close any program holding the target file and retry",
            exit_code=EXIT_NET,
        )
    _remove_if_exists(state_path)
    _remove_if_exists(state_path + ".tmp")
    lock.release()
    return sha


# ---------------------------------------------------------------------------
# result and emission


def _base_result(status):
    return {
        "ok": status in ("downloaded", "resumed", "already_exists", "dry_run", "cleaned"),
        "status": status,
        "url": _CTX.get("url"),
        "final_url": _CTX.get("final_url"),
        "path": _CTX.get("path"),
        "total_bytes": _CTX.get("total_bytes"),
        "bytes": _CTX.get("bytes", 0),
        "sha256": _CTX.get("sha256"),
        "connections": _CTX.get("connections"),
        "range_supported": _CTX.get("range_supported"),
        "resumed_from_bytes": _CTX.get("resumed_from_bytes", 0),
        "restarted": _CTX.get("restarted", False),
        "duration_seconds": round(time.time() - _CTX.get("started", time.time()), 2),
        "error": None,
    }


def _result_success(status):
    result = _base_result(status)
    result["ok"] = True
    return result


def _error_result(error):
    result = _base_result("error")
    result["ok"] = False
    detail = {"code": error.code, "message": error.message}
    if error.hint:
        detail["hint"] = error.hint
    result["error"] = detail
    return result


def _interrupted_result():
    result = _base_result("interrupted")
    result["ok"] = False
    result["error"] = {
        "code": "interrupted",
        "message": "download interrupted; partial state kept for resume",
        "hint": "rerun the same command to resume",
    }
    return result


def _print_error(result):
    error = result.get("error") or {}
    sys.stderr.write("ERROR [%s] %s\n" % (error.get("code", "error"), error.get("message", "")))
    if error.get("hint"):
        sys.stderr.write("HINT: %s\n" % error["hint"])
    sys.stderr.flush()


def _emit(args, result):
    if args.json:
        sys.stdout.write(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
        sys.stdout.flush()
        if not result["ok"]:
            _print_error(result)
        return

    status = result["status"]
    if status in ("downloaded", "resumed"):
        verb = "Resumed and saved" if status == "resumed" else "Saved"
        sys.stdout.write(
            "%s %s to %s in %.2fs using %s connection(s)\n"
            % (verb, _fmt_size(result["bytes"]), result["path"],
               result["duration_seconds"], result["connections"])
        )
        if result.get("resumed_from_bytes"):
            sys.stdout.write("Resumed from %s\n" % _fmt_size(result["resumed_from_bytes"]))
        if result.get("sha256"):
            sys.stdout.write("SHA-256: %s\n" % result["sha256"])
        sys.stdout.flush()
    elif status == "already_exists":
        sys.stdout.write("Already complete: %s (%s)\n" % (result["path"], _fmt_size(result["bytes"])))
        if result.get("sha256"):
            sys.stdout.write("SHA-256: %s\n" % result["sha256"])
        sys.stdout.flush()
    elif status == "dry_run":
        plan = result.get("plan") or {}
        sys.stdout.write("Plan: %s\n" % plan.get("path"))
        sys.stdout.write(
            "Size: %s | range: %s | segments: %s | connections: %s\n"
            % (_fmt_size(plan.get("total_bytes")), plan.get("range_supported"),
               plan.get("segments"), result.get("connections"))
        )
        sys.stdout.flush()
    elif status == "cleaned":
        removed = result.get("removed") or []
        if removed:
            sys.stdout.write("Cleaned:\n")
            for path in removed:
                sys.stdout.write("  %s\n" % path)
        else:
            sys.stdout.write("Nothing to clean for %s\n" % result["path"])
        sys.stdout.flush()
    else:
        _print_error(result)


# ---------------------------------------------------------------------------
# planning helpers


def _handle_existing(args, out, probe):
    try:
        size = os.path.getsize(out)
    except OSError as exc:
        raise DownloadError("io_error", "could not stat target: %s" % exc, exit_code=EXIT_NET)
    sha = None
    if args.sha256:
        sha = _sha256_file(out)
        if sha.lower() != args.sha256:
            raise DownloadError(
                "verification_failed",
                "existing file SHA-256 mismatch: expected %s, got %s" % (args.sha256, sha),
                hint="pass --overwrite to download it again",
                exit_code=EXIT_VERIFY,
            )
    elif probe.total_size is None or size != probe.total_size:
        raise DownloadError(
            "target_exists",
            "target already exists: %s (%d bytes)" % (out, size),
            hint="pass --overwrite to replace it, or choose another -o",
            exit_code=EXIT_CONFLICT,
        )
    else:
        _info(args, "target already exists with the expected size; skipping download")
    _CTX["bytes"] = size
    _CTX["sha256"] = sha
    _CTX["connections"] = 0
    return _result_success("already_exists")


def _do_clean(args):
    out = _resolve_clean_path(args)
    _CTX["path"] = out
    lock_path = out + ".part.lock"
    if os.path.exists(lock_path):
        info = _read_json(lock_path)
        pid = info.get("pid") if isinstance(info, dict) else None
        if isinstance(pid, int) and pid != os.getpid() and _process_alive(pid):
            raise DownloadError(
                "locked",
                "download PID %d is still running for %s" % (pid, out),
                hint="wait for it to finish, then clean",
                exit_code=EXIT_LOCKED,
            )
    removed = []
    for path in (out + ".part", out + ".part.json", out + ".part.json.tmp", lock_path):
        if os.path.exists(path):
            try:
                os.remove(path)
            except OSError as exc:
                raise DownloadError("io_error", "could not remove %s: %s" % (path, exc), exit_code=EXIT_NET)
            removed.append(path)
    result = _result_success("cleaned")
    result["removed"] = removed
    return result


# ---------------------------------------------------------------------------
# transfer orchestration


def _transfer_multi(args, probe, out, part, state_path, lock, opener, url, headers,
                    stop, interrupted, total, limiter=None):
    parent = os.path.dirname(out) or "."
    effective = _effective_connections(total, args, probe) or 1
    _CTX["connections"] = effective
    had_part = os.path.exists(part)
    had_state = os.path.exists(state_path)
    state = _read_json(state_path) if (had_part and had_state) else None
    resumed = False
    if state is not None and _state_compatible(state, probe, part, out):
        segments = state["segments"]
        resumed = True
        state["connections"] = effective
        state["final_url"] = probe.final_url
        if args.adaptive and len(segments) > effective:
            _info(args, "resuming %d stored segments (above the current -n %d cap); reusing the saved layout"
                  % (len(segments), effective))
        _debug(args, "resuming from existing segment state")
    else:
        if had_part or had_state:
            _info(args, "partial download is incompatible with the current resource; restarting")
        _remove_if_exists(part)
        _remove_if_exists(state_path)
        _remove_if_exists(state_path + ".tmp")
        start_count = _initial_segment_count(args, effective)
        segments = _make_segments(total, start_count)
        state = _new_state("multi", url, probe, out, total, effective, segments)
        try:
            with open(part, "wb") as handle:
                handle.truncate(total)
        except OSError as exc:
            raise DownloadError(
                "io_error",
                "could not create partial file: %s" % exc,
                hint="check free disk space and permissions",
                exit_code=EXIT_NET,
            )
        _atomic_write_json(state_path, state)

    initial = sum(int(segment.get("done", 0)) for segment in segments)
    _CTX["resumed_from_bytes"] = initial
    _CTX["restarted"] = bool((had_part or had_state) and not resumed)
    _CTX["range_supported"] = True
    _check_disk(parent, max(0, total - initial))

    objects = [Seg(int(segment["start"]), int(segment["end"]), int(segment.get("done", 0)))
               for segment in segments]
    progress = Progress(total, initial)
    if_range = None
    if initial < total:
        if probe.etag and not probe.etag.strip().startswith("W/"):
            if_range = probe.etag
        elif probe.last_modified:
            if_range = probe.last_modified

    manager = TransferManager(
        args, objects, effective, args.adaptive, stop, interrupted,
        opener, url, headers, part, if_range, progress, limiter,
    )

    def checkpoint():
        state["updated_at"] = _now_iso()
        state["segments"] = manager.snapshot()
        _atomic_write_json(state_path, state)
        lock.touch()

    reporter = Reporter(args, progress, checkpoint, sys.stderr.isatty())
    reporter.start()
    try:
        if initial < total:
            manager.start()
        if interrupted.is_set():
            raise Interrupted()
    finally:
        reporter.stop()
    if reporter.error is not None:
        _debug(args, "state checkpoint failed: %s" % reporter.error)

    sha = _finalize(args, part, out, state, state_path, lock, progress, total)
    _CTX["bytes"] = total
    _CTX["sha256"] = sha
    return _result_success("resumed" if resumed else "downloaded")


def _transfer_single(args, probe, out, part, state_path, lock, opener, url, headers,
                     stop, interrupted, total, limiter=None):
    parent = os.path.dirname(out) or "."
    had_part = os.path.exists(part)
    had_state = os.path.exists(state_path)
    if had_part or had_state:
        _info(args, "single-stream downloads cannot resume; restarting")
        _remove_if_exists(part)
        _remove_if_exists(state_path)
        _remove_if_exists(state_path + ".tmp")

    state = _new_state("single", url, probe, out, total, 1, [])
    state["bytes"] = 0
    _check_disk(parent, total)
    try:
        _atomic_write_json(state_path, state)
    except OSError as exc:
        raise DownloadError("io_error", "could not write state file: %s" % exc, exit_code=EXIT_NET)

    progress = Progress(total or 0, 0)
    _CTX["connections"] = 1
    _CTX["range_supported"] = bool(probe.supports_range)
    _CTX["restarted"] = bool(had_part or had_state)

    def checkpoint():
        state["updated_at"] = _now_iso()
        state["bytes"] = progress.done
        state["total_size"] = progress.total
        _atomic_write_json(state_path, state)
        lock.touch()

    reporter = Reporter(args, progress, checkpoint, sys.stderr.isatty())
    reporter.start()
    try:
        _download_single(args, opener, url, headers, part, probe, progress, stop, limiter)
        if interrupted.is_set():
            raise Interrupted()
    finally:
        reporter.stop()
    if reporter.error is not None:
        _debug(args, "state checkpoint failed: %s" % reporter.error)

    sha = _finalize(args, part, out, state, state_path, lock, progress, progress.total)
    _CTX["bytes"] = progress.done
    _CTX["sha256"] = sha
    return _result_success("downloaded")


def _transfer(args, probe, out, part, state_path, lock, opener, url, headers, stop,
              interrupted, limiter=None):
    total = probe.total_size
    _CTX["path"] = out
    if total == 0:
        _check_disk(os.path.dirname(out) or ".", 0)
        try:
            with open(part, "wb"):
                pass
        except OSError as exc:
            raise DownloadError("io_error", "could not create empty file: %s" % exc, exit_code=EXIT_NET)
        state = _new_state("multi", url, probe, out, 0, 0, [])
        try:
            _atomic_write_json(state_path, state)
        except OSError as exc:
            raise DownloadError("io_error", "could not write state file: %s" % exc, exit_code=EXIT_NET)
        progress = Progress(0, 0)
        sha = _finalize(args, part, out, state, state_path, lock, progress, 0)
        _CTX["bytes"] = 0
        _CTX["sha256"] = sha
        _CTX["connections"] = 0
        return _result_success("downloaded")

    if probe.supports_range and not args.no_range and total is not None:
        return _transfer_multi(args, probe, out, part, state_path, lock, opener, url,
                               headers, stop, interrupted, total, limiter)
    return _transfer_single(args, probe, out, part, state_path, lock, opener, url,
                            headers, stop, interrupted, total, limiter)


# ---------------------------------------------------------------------------
# CLI


def _init_ctx(args):
    _CTX.clear()
    _CTX.update({
        "started": time.time(),
        "url": getattr(args, "url", None),
        "final_url": None,
        "path": None,
        "total_bytes": None,
        "bytes": 0,
        "sha256": None,
        "connections": args.connections,
        "range_supported": None,
        "resumed_from_bytes": 0,
        "restarted": False,
    })


def _build_parser():
    parser = argparse.ArgumentParser(
        prog=PROG,
        description="Resumable multi-connection HTTP(S) downloader (stdlib only).",
    )
    parser.add_argument("urls", nargs="*", metavar="URL",
                        help="http(s) URL(s) to download; multiple URLs run as a batch queue")
    parser.add_argument("--urls-file", default=None, metavar="PATH",
                        help="read URLs from a file (one per line, # comments)")
    parser.add_argument("--fail-fast", action="store_true",
                        help="stop a batch at the first failed URL")
    output = parser.add_mutually_exclusive_group()
    output.add_argument("-o", "--output", metavar="PATH",
                        help="exact output path (file, or existing directory)")
    output.add_argument("-d", "--dir", metavar="DIR",
                        help="destination directory; filename is derived")
    parser.add_argument("--overwrite", action="store_true",
                        help="replace an existing final file and discard partial state")
    parser.add_argument("--clean", action="store_true",
                        help="delete partial artifacts for the target and exit")
    parser.add_argument("--dry-run", action="store_true",
                        help="probe and print the plan only; writes nothing")
    parser.add_argument("-n", "--connections", type=int, default=8, metavar="N",
                        help="parallel connections, 1..32 (default 8); with --adaptive it is the ramp cap")
    parser.add_argument("--adaptive", action="store_true",
                        help="IDM-style adaptive mode: start with half the segments and split lagging ones up to -n")
    parser.add_argument("--min-chunk-size", type=_parse_size, default=DEFAULT_MIN_CHUNK,
                        metavar="BYTES", help="smallest initial segment size (default 1 MiB)")
    parser.add_argument("--no-range", action="store_true", help="force single-stream mode")
    parser.add_argument("--timeout", type=float, default=30.0, metavar="SEC",
                        help="socket timeout in seconds (default 30)")
    parser.add_argument("--retries", type=int, default=5, metavar="N",
                        help="retries per segment (default 5)")
    parser.add_argument("-H", "--header", action="append", default=[], metavar="'K: V'",
                        help="extra request header (repeatable)")
    parser.add_argument("--user-agent", default=None, metavar="UA", help="override User-Agent")
    parser.add_argument("--limit-rate", type=_parse_rate, default=0, metavar="RATE",
                        help="total download bandwidth cap, e.g. 500K or 2M (0 = unlimited)")
    parser.add_argument("--referer", default=None, metavar="URL", help="set the Referer header")
    parser.add_argument("--insecure", action="store_true",
                        help="disable TLS certificate verification")
    parser.add_argument("--sha256", default=None, metavar="HEX",
                        help="expected SHA-256 of the final file")
    parser.add_argument("--no-hash", action="store_true",
                        help="skip final SHA-256 computation")
    parser.add_argument("--no-lock", action="store_true", help="skip the lock file")
    parser.add_argument("--progress", choices=("auto", "always", "never"), default="auto",
                        help="progress mode (default auto)")
    parser.add_argument("--json", action="store_true", help="print a JSON result on stdout")
    parser.add_argument("-q", "--quiet", action="store_true", help="suppress progress output")
    parser.add_argument("-v", "--verbose", action="store_true", help="debug output on stderr")
    parser.add_argument("--version", action="version", version="%s %s" % (PROG, VERSION))
    return parser


def _validate_args(args):
    if not 1 <= args.connections <= MAX_CONNECTIONS:
        raise DownloadError(
            "usage",
            "--connections must be between 1 and %d" % MAX_CONNECTIONS,
            exit_code=EXIT_USAGE,
        )
    if args.timeout <= 0:
        raise DownloadError("usage", "--timeout must be positive", exit_code=EXIT_USAGE)
    if args.retries < 0:
        raise DownloadError("usage", "--retries must be >= 0", exit_code=EXIT_USAGE)
    if args.min_chunk_size <= 0:
        raise DownloadError("usage", "--min-chunk-size must be positive", exit_code=EXIT_USAGE)
    if args.sha256:
        text = args.sha256.strip()
        if not re.fullmatch(r"[0-9a-fA-F]{64}", text):
            raise DownloadError(
                "usage",
                "--sha256 must be a 64-character hexadecimal digest",
                exit_code=EXIT_USAGE,
            )
        args.sha256 = text.lower()


def _install_signal_handlers(stop, interrupted):
    def handler(signum, frame):  # noqa: ARG001
        interrupted.set()
        stop.set()

    for name in ("SIGINT", "SIGTERM", "SIGBREAK"):
        sig = getattr(signal, name, None)
        if sig is None:
            continue
        try:
            signal.signal(sig, handler)
        except (ValueError, OSError, RuntimeError):
            pass


def run(args, stop=None, interrupted=None, limiter=None):
    url, extra_headers = _normalize_url(args.url)
    _CTX["url"] = url
    headers = _build_headers(args, extra_headers)
    opener = _build_opener(args)
    if stop is None:
        stop = threading.Event()
        interrupted = threading.Event()
        _install_signal_handlers(stop, interrupted)
    elif interrupted is None:
        interrupted = threading.Event()
    if limiter is None:
        limiter = RateLimiter(getattr(args, "limit_rate", 0), stop)

    if args.clean:
        return _do_clean(args)

    probe = _probe_url(opener, url, headers, args)
    _CTX["final_url"] = probe.final_url
    _CTX["total_bytes"] = probe.total_size
    _CTX["range_supported"] = probe.supports_range
    out = _resolve_output_path(args, probe)
    _CTX["path"] = out
    _debug(args, "probe total=%s range=%s etag=%r"
           % (probe.total_size, probe.supports_range, probe.etag))

    if args.dry_run:
        effective = _effective_connections(probe.total_size, args, probe)
        mode = "multi" if (probe.supports_range and not args.no_range
                           and probe.total_size is not None) else "single"
        _CTX["connections"] = effective if mode == "multi" else 1
        result = _result_success("dry_run")
        result["plan"] = {
            "filename": os.path.basename(out),
            "path": out,
            "segments": _initial_segment_count(args, effective) if mode == "multi" else 0,
            "total_bytes": probe.total_size,
            "range_supported": probe.supports_range,
        }
        return result

    if os.path.exists(out) and not args.overwrite:
        return _handle_existing(args, out, probe)

    part = out + ".part"
    state_path = part + ".json"
    lock_path = part + ".lock"
    parent = os.path.dirname(out) or "."
    try:
        os.makedirs(parent, exist_ok=True)
    except OSError as exc:
        raise DownloadError(
            "io_error",
            "could not create destination directory %s: %s" % (parent, exc),
            hint="check the path and permissions",
            exit_code=EXIT_NET,
        )

    lock = Lock(lock_path, not args.no_lock)
    lock.acquire()
    try:
        if args.overwrite:
            for path in (out, part, state_path, state_path + ".tmp"):
                _remove_if_exists(path)
        return _transfer(args, probe, out, part, state_path, lock, opener, url,
                         headers, stop, interrupted, limiter)
    finally:
        lock.release()


def _collect_urls(args):
    urls = [str(item).strip() for item in (getattr(args, "urls", None) or [])
            if str(item).strip()]
    path = getattr(args, "urls_file", None)
    if path:
        try:
            with open(os.path.expanduser(path), "r", encoding="utf-8-sig") as handle:
                for line in handle:
                    line = line.strip()
                    if line and not line.startswith("#"):
                        urls.append(line)
        except OSError as exc:
            raise DownloadError(
                "usage",
                "could not read --urls-file %s: %s" % (path, exc),
                exit_code=EXIT_USAGE,
            )
    if not urls:
        raise DownloadError(
            "usage",
            "no URL provided; pass one or more URLs or use --urls-file",
            exit_code=EXIT_USAGE,
        )
    return urls


def _validate_batch_args(args, urls):
    if len(urls) > 1:
        if args.output:
            raise DownloadError(
                "usage",
                "-o/--output can only be used with a single URL",
                hint="use -d for batch downloads",
                exit_code=EXIT_USAGE,
            )
        if args.clean:
            raise DownloadError(
                "usage",
                "--clean can only be used with a single URL",
                exit_code=EXIT_USAGE,
            )


def _emit_batch(args, envelope):
    if args.json:
        sys.stdout.write(json.dumps(envelope, ensure_ascii=False, indent=2) + "\n")
        sys.stdout.flush()
        for result in envelope["files"]:
            if not result.get("ok"):
                _print_error(result)
        return
    total = envelope["urls"]
    for index, result in enumerate(envelope["files"], 1):
        if result.get("ok"):
            sys.stdout.write("[%d/%d] %s: %s\n"
                             % (index, total, result["status"], result["path"]))
        else:
            error = result.get("error") or {}
            sys.stdout.write("[%d/%d] FAILED %s: %s\n"
                             % (index, total, error.get("code"), result.get("url")))
            _print_error(result)
    sys.stdout.write("Batch: %d succeeded, %d failed, %d skipped\n"
                     % (envelope["succeeded"], envelope["failed"], envelope["skipped"]))
    sys.stdout.flush()


def _run_batch(args, urls):
    stop = threading.Event()
    interrupted = threading.Event()
    _install_signal_handlers(stop, interrupted)
    limiter = RateLimiter(getattr(args, "limit_rate", 0), stop)
    started = time.time()
    files = []
    succeeded = failed = 0
    first_code = 0
    for url in urls:
        if interrupted.is_set():
            break
        sub_args = copy.copy(args)
        sub_args.url = url
        sub_args.urls = []
        sub_args.urls_file = None
        sub_args.output = None
        _init_ctx(sub_args)
        _CTX["url"] = url
        result = None
        code = EXIT_NET
        try:
            result = run(sub_args, stop=stop, interrupted=interrupted, limiter=limiter)
        except Interrupted:
            result = _interrupted_result()
            code = EXIT_INTERRUPTED
        except DownloadError as exc:
            result = _error_result(exc)
            code = exc.exit_code
        except KeyboardInterrupt:
            result = _interrupted_result()
            code = EXIT_INTERRUPTED
        except Exception as exc:  # noqa: BLE001 - one bad URL must not kill the queue
            error = DownloadError("unexpected", "%s: %s" % (type(exc).__name__, exc),
                                  exit_code=EXIT_NET)
            result = _error_result(error)
            code = EXIT_NET
        files.append(result)
        if result.get("ok"):
            succeeded += 1
        else:
            failed += 1
            if first_code == 0:
                first_code = code
            if args.fail_fast or interrupted.is_set():
                break
    skipped = len(urls) - len(files)
    if interrupted.is_set() and first_code == 0:
        first_code = EXIT_INTERRUPTED
    envelope = {
        "ok": failed == 0 and skipped == 0 and not interrupted.is_set(),
        "status": "batch",
        "urls": len(urls),
        "succeeded": succeeded,
        "failed": failed,
        "skipped": skipped,
        "duration_seconds": round(time.time() - started, 2),
        "files": files,
    }
    _emit_batch(args, envelope)
    if envelope["ok"]:
        return EXIT_OK
    return first_code or EXIT_NET


def main(argv=None):
    _setup_stdio()
    parser = _build_parser()
    args = parser.parse_args(argv)
    _init_ctx(args)
    try:
        urls = _collect_urls(args)
        _CTX["url"] = urls[0]
        _validate_args(args)
        _validate_batch_args(args, urls)
        if len(urls) == 1:
            args.url = urls[0]
            args.urls = []
            result = run(args)
            _emit(args, result)
            return EXIT_OK
        return _run_batch(args, urls)
    except Interrupted:
        result = _interrupted_result()
        _emit(args, result)
        return EXIT_INTERRUPTED
    except DownloadError as exc:
        result = _error_result(exc)
        _emit(args, result)
        return exc.exit_code
    except RangeLost as exc:
        error = DownloadError(
            "range_lost",
            "server stopped honoring Range requests: %s" % exc,
            hint="partial state kept; rerun to restart this download as a single stream",
            exit_code=EXIT_NET,
        )
        result = _error_result(error)
        _emit(args, result)
        return EXIT_NET
    except KeyboardInterrupt:
        result = _interrupted_result()
        _emit(args, result)
        return EXIT_INTERRUPTED
    except Exception as exc:  # noqa: BLE001 - last-resort CLI guard
        if getattr(args, "verbose", False):
            import traceback

            traceback.print_exc()
        error = DownloadError("unexpected", "%s: %s" % (type(exc).__name__, exc),
                              exit_code=EXIT_NET)
        result = _error_result(error)
        _emit(args, result)
        return EXIT_NET


if __name__ == "__main__":
    sys.exit(main())
