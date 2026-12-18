#!/usr/bin/env python3
# -*- coding: utf-8 -*-
r"""多线程下载器桌面界面（Tkinter，标准库，无第三方依赖）。

它本身不实现下载协议，而是调用已安装的
``...\.dsh\skills\multithread-download\scripts\download.py``：

* 每个链接一个子进程，队列顺序执行；
* 通过目标目录里的 ``*.part.json`` 实时读取分段进度；
* 关闭/取消后重新开始同一链接即可断点续传；
* 支持连接数、自适应、总限速、SHA-256、覆盖、请求头、日志。

双击 ``多线程下载器.lnk`` 即可启动（shortcut 由安装脚本创建）。
"""

from __future__ import annotations

import ctypes
import json
import os
import queue
import re
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import urllib.parse
from datetime import datetime
from pathlib import Path
import tkinter as tk
from tkinter import filedialog, messagebox, ttk

APP_TITLE = "多线程下载器"
APP_VERSION = "1.0"
SETTINGS_DIR = Path(os.environ.get("APPDATA") or Path.home()) / "MultithreadDownloadUI"
SETTINGS_FILE = SETTINGS_DIR / "settings.json"
LOG_FILE = SETTINGS_DIR / "ui.log"
CREATE_NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)
_LOG_LOCK = threading.Lock()

RATE_CHOICES = ("不限速", "1M", "2M", "5M", "10M", "20M", "50M")
SHA_RE = re.compile(r"^[0-9a-fA-F]{64}$")
RATE_RE = re.compile(r"^(\d+)([KMG])?$", re.IGNORECASE)


# ---------------------------------------------------------------------------
# helpers


def enable_dpi_awareness():
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(1)
    except Exception:
        try:
            ctypes.windll.user32.SetProcessDPIAware()
        except Exception:
            pass


def disk_log(message):
    try:
        SETTINGS_DIR.mkdir(parents=True, exist_ok=True)
        stamp = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
        with _LOG_LOCK:
            with open(LOG_FILE, "a", encoding="utf-8") as handle:
                handle.write("[%s] %s\n" % (stamp, message))
    except Exception:
        pass


def find_downloader():
    candidates = []
    env = os.environ.get("MTD_DOWNLOADER")
    if env:
        candidates.append(Path(env))
    here = Path(__file__).resolve()
    candidates.append(here.parent.parent / "scripts" / "download.py")
    candidates.append(Path(os.path.expanduser(
        r"~\.dsh\skills\multithread-download\scripts\download.py")))
    candidates.append(Path(
        r"C:\Users\lzy\.dsh\skills\multithread-download\scripts\download.py"))
    for candidate in candidates:
        try:
            if candidate.is_file():
                return candidate
        except OSError:
            continue
    return None


def console_python():
    executable = Path(sys.executable)
    sibling = executable.with_name("python.exe")
    if sibling.is_file():
        return str(sibling)
    return str(executable)


def normalize_url(value):
    try:
        parts = urllib.parse.urlsplit(str(value).strip())
        host = parts.netloc.lower()
        return (parts.scheme.lower(), host, parts.path or "/", parts.query)
    except Exception:
        return None


def parse_urls(text):
    urls = []
    rejected = []
    for raw in str(text).splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        for token in line.split():
            if token.lower().startswith(("http://", "https://")):
                if token not in urls:
                    urls.append(token)
            else:
                rejected.append(token)
    return urls, rejected


def parse_headers(text):
    headers = []
    for raw in str(text).splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if ":" not in line:
            raise ValueError("请求头格式应为 “名称: 值”：%s" % line)
        name = line.split(":", 1)[0].strip()
        if not name:
            raise ValueError("请求头名称为空：%s" % line)
        headers.append(line)
    return headers


def parse_rate(text):
    value = str(text).strip()
    if not value or value in ("不限速", "0", "none", "off", "unlimited"):
        return "0"
    if not RATE_RE.fullmatch(value):
        raise ValueError("限速格式应为 数字+K/M/G，例如 2M、500K；留空或选不限速表示不限制")
    return value.upper()


def format_bytes(value):
    if value is None:
        return "?"
    try:
        number = float(value)
    except (TypeError, ValueError):
        return "?"
    units = ("B", "KiB", "MiB", "GiB", "TiB")
    index = 0
    while number >= 1024 and index < len(units) - 1:
        number /= 1024.0
        index += 1
    if index == 0:
        return "%d B" % int(number)
    return "%.1f %s" % (number, units[index])


def format_speed(value):
    return format_bytes(value) + "/s" if value else "-"


def display_name(url):
    try:
        parts = urllib.parse.urlsplit(url)
        name = os.path.basename(parts.path.rstrip("/"))
        if name:
            return name[:70]
        return (parts.netloc or url)[:70]
    except Exception:
        return url[:70]


def progress_from_state(data):
    total = data.get("total_size")
    if data.get("mode") == "multi":
        done = sum(int(segment.get("done", 0))
                   for segment in data.get("segments", [])
                   if isinstance(segment, dict))
    else:
        done = int(data.get("bytes", 0) or 0)
    return done, total


def find_state(dest, url):
    """Find the newest matching ``<file>.part.json`` in *dest*."""
    target = normalize_url(url)
    best = None
    try:
        paths = list(Path(dest).glob("*.part.json"))
    except OSError:
        return None
    for path in paths:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        state_urls = [data.get("url"), data.get("final_url")]
        if not any(candidate and normalize_url(candidate) == target
                   for candidate in state_urls):
            continue
        try:
            mtime = path.stat().st_mtime
        except OSError:
            mtime = 0.0
        if best is None or mtime > best[0]:
            done, total = progress_from_state(data)
            output = str(path)[: -len(".part.json")]
            best = (mtime, output, done, total)
    return best[1:] if best else None


def parse_final_json(text):
    if not text:
        return None
    text = text.strip()
    try:
        value = json.loads(text)
        return value if isinstance(value, dict) else None
    except ValueError:
        start = text.find("{")
        end = text.rfind("}")
        if start >= 0 and end > start:
            try:
                value = json.loads(text[start:end + 1])
                return value if isinstance(value, dict) else None
            except ValueError:
                return None
    return None


def build_command(downloader, url, dest, options):
    args = [
        options["python"], str(downloader), url,
        "-d", dest,
        "-n", str(options["connections"]),
        "--json", "--progress", "never", "--quiet",
    ]
    if options["adaptive"]:
        args.append("--adaptive")
    if options["rate"] and options["rate"] != "0":
        args.extend(["--limit-rate", options["rate"]])
    if options["sha256"]:
        args.extend(["--sha256", options["sha256"]])
    if options["overwrite"]:
        args.append("--overwrite")
    for header in options["headers"]:
        args.extend(["-H", header])
    return args


class Job:
    def __init__(self, index, url, row):
        self.index = index
        self.url = url
        self.row = row
        self.path = ""
        self.done = 0
        self.total = None
        self.speed = 0.0
        self.finished = False
        self.status = "等待"
        self.proc = None


# ---------------------------------------------------------------------------
# application


class DownloaderApp:
    def __init__(self, root):
        self.root = root
        self.downloader = find_downloader()
        self.running = False
        self.cancel_event = threading.Event()
        self.worker = None
        self.jobs = []
        self.job_by_row = {}
        self.events = queue.Queue()

        self._configure_window()
        self._build_ui()
        self._load_settings()
        self._log("界面已启动；下载器：%s" % (self.downloader or "未找到"))
        if self.downloader is None:
            self.status_var.set("未找到 download.py，请先安装 multithread-download 技能")
        self.root.after(100, self._poll_events)

    # -- window ----------------------------------------------------------

    def _configure_window(self):
        self.root.title("%s v%s" % (APP_TITLE, APP_VERSION))
        self.root.geometry("1180x900")
        self.root.minsize(1000, 700)
        try:
            self.root.option_add("*Font", ("Microsoft YaHei UI", 10))
        except Exception:
            pass
        style = ttk.Style(self.root)
        for theme in ("vista", "clam", "default"):
            if theme in style.theme_names():
                try:
                    style.theme_use(theme)
                    break
                except tk.TclError:
                    continue
        style.configure("Treeview", rowheight=26, font=("Microsoft YaHei UI", 9))
        style.configure("Treeview.Heading", font=("Microsoft YaHei UI", 9, "bold"))
        style.configure("Title.TLabel", font=("Microsoft YaHei UI", 15, "bold"))
        style.configure("Hint.TLabel", foreground="#666666")
        style.configure("Start.TButton", font=("Microsoft YaHei UI", 10, "bold"))
        self.root.protocol("WM_DELETE_WINDOW", self._on_close)
        self.root.report_callback_exception = self._report_exception

    def _build_ui(self):
        outer = ttk.Frame(self.root, padding=10)
        outer.pack(fill="both", expand=True)
        outer.columnconfigure(0, weight=1)
        outer.rowconfigure(4, weight=1)

        header = ttk.Frame(outer)
        header.grid(row=0, column=0, sticky="ew", pady=(0, 8))
        ttk.Label(header, text=APP_TITLE, style="Title.TLabel").pack(side="left")
        ttk.Label(
            header,
            text="  多线程 · 断点续传 · 自适应 · 总限速",
            style="Hint.TLabel",
        ).pack(side="left", padx=(6, 0))
        self.status_var = tk.StringVar(value="就绪")
        ttk.Label(header, textvariable=self.status_var, style="Hint.TLabel").pack(side="right")

        # URLs
        url_frame = ttk.LabelFrame(outer, text="下载链接（每行一个，可一次粘贴多个）", padding=8)
        url_frame.grid(row=1, column=0, sticky="ew", pady=(0, 8))
        text_wrap = ttk.Frame(url_frame)
        text_wrap.pack(fill="x", expand=True)
        self.url_text = tk.Text(text_wrap, height=5, undo=True, wrap="none")
        url_scroll = ttk.Scrollbar(text_wrap, orient="vertical", command=self.url_text.yview)
        self.url_text.configure(yscrollcommand=url_scroll.set)
        self.url_text.pack(side="left", fill="both", expand=True)
        url_scroll.pack(side="right", fill="y")
        url_buttons = ttk.Frame(url_frame)
        url_buttons.pack(fill="x", pady=(6, 0))
        ttk.Button(url_buttons, text="从剪贴板粘贴", command=self._paste_clipboard).pack(side="left")
        ttk.Button(url_buttons, text="清空链接", command=lambda: self.url_text.delete("1.0", "end")).pack(
            side="left", padx=(6, 0))
        ttk.Label(url_buttons, text="只支持 http:// 和 https://", style="Hint.TLabel").pack(
            side="right")

        # options
        options = ttk.LabelFrame(outer, text="下载设置", padding=8)
        options.grid(row=2, column=0, sticky="ew", pady=(0, 8))
        options.columnconfigure(1, weight=1)
        options.columnconfigure(4, weight=1)

        ttk.Label(options, text="保存目录").grid(row=0, column=0, sticky="w")
        self.dest_var = tk.StringVar(value=str(Path.home() / "Downloads"))
        dest_entry = ttk.Entry(options, textvariable=self.dest_var)
        dest_entry.grid(row=0, column=1, columnspan=4, sticky="ew", padx=(6, 6))
        ttk.Button(options, text="浏览…", command=self._browse_dest).grid(row=0, column=5, sticky="e")

        ttk.Label(options, text="连接数").grid(row=1, column=0, sticky="w", pady=(8, 0))
        self.conn_var = tk.StringVar(value="8")
        ttk.Spinbox(options, from_=1, to=32, width=5, textvariable=self.conn_var).grid(
            row=1, column=1, sticky="w", padx=(6, 18), pady=(8, 0))
        self.adaptive_var = tk.BooleanVar(value=False)
        ttk.Checkbutton(options, text="自适应（慢段自动拆分）", variable=self.adaptive_var).grid(
            row=1, column=2, sticky="w", pady=(8, 0))
        ttk.Label(options, text="总限速").grid(row=1, column=3, sticky="w", padx=(18, 0), pady=(8, 0))
        self.limit_var = tk.StringVar(value="不限速")
        ttk.Combobox(options, textvariable=self.limit_var, values=RATE_CHOICES, width=8).grid(
            row=1, column=4, sticky="w", padx=(6, 18), pady=(8, 0))
        self.overwrite_var = tk.BooleanVar(value=False)
        ttk.Checkbutton(options, text="覆盖已有文件", variable=self.overwrite_var).grid(
            row=1, column=5, sticky="w", pady=(8, 0))

        ttk.Label(options, text="SHA-256").grid(row=2, column=0, sticky="w", pady=(8, 0))
        self.sha_var = tk.StringVar(value="")
        ttk.Entry(options, textvariable=self.sha_var).grid(
            row=2, column=1, columnspan=5, sticky="ew", padx=(6, 0), pady=(8, 0))
        ttk.Label(options, text="可选；仅单个链接时生效", style="Hint.TLabel").grid(
            row=3, column=1, columnspan=5, sticky="w", padx=(6, 0))

        ttk.Label(options, text="请求头").grid(row=4, column=0, sticky="nw", pady=(8, 0))
        self.headers_text = tk.Text(options, height=2, undo=True, wrap="none")
        self.headers_text.grid(row=4, column=1, columnspan=5, sticky="ew", padx=(6, 0), pady=(8, 0))
        ttk.Label(options, text="可选；每行一个 “名称: 值”，例如 Cookie: session=…", style="Hint.TLabel").grid(
            row=5, column=1, columnspan=5, sticky="w", padx=(6, 0))

        # actions
        actions = ttk.Frame(outer)
        actions.grid(row=3, column=0, sticky="ew", pady=(0, 8))
        self.start_btn = ttk.Button(actions, text="开始下载", style="Start.TButton",
                                    command=self._start)
        self.start_btn.pack(side="left")
        self.cancel_btn = ttk.Button(actions, text="取消", command=self._cancel, state="disabled")
        self.cancel_btn.pack(side="left", padx=(8, 0))
        ttk.Button(actions, text="打开下载目录", command=self._open_dest).pack(side="left", padx=(8, 0))
        ttk.Button(actions, text="清空列表", command=self._clear_jobs).pack(side="left", padx=(8, 0))

        # queue
        queue_frame = ttk.LabelFrame(outer, text="任务队列（双击行可打开文件）", padding=6)
        queue_frame.grid(row=4, column=0, sticky="nsew", pady=(0, 8))
        columns = ("index", "name", "status", "progress", "done", "speed", "path")
        self.tree = ttk.Treeview(queue_frame, columns=columns, show="headings", height=8)
        headings = {
            "index": ("#", 42, "center"),
            "name": ("文件", 230, "w"),
            "status": ("状态", 105, "w"),
            "progress": ("进度", 78, "e"),
            "done": ("已下载", 145, "e"),
            "speed": ("速度", 95, "e"),
            "path": ("保存位置", 360, "w"),
        }
        for key, (text, width, anchor) in headings.items():
            self.tree.heading(key, text=text)
            self.tree.column(key, width=width, anchor=anchor, stretch=(key in ("name", "path")))
        tree_y = ttk.Scrollbar(queue_frame, orient="vertical", command=self.tree.yview)
        tree_x = ttk.Scrollbar(queue_frame, orient="horizontal", command=self.tree.xview)
        self.tree.configure(yscrollcommand=tree_y.set, xscrollcommand=tree_x.set)
        self.tree.grid(row=0, column=0, sticky="nsew")
        tree_y.grid(row=0, column=1, sticky="ns")
        tree_x.grid(row=1, column=0, sticky="ew")
        queue_frame.rowconfigure(0, weight=1)
        queue_frame.columnconfigure(0, weight=1)
        self.tree.tag_configure("done", foreground="#0a7a2f")
        self.tree.tag_configure("exists", foreground="#0a7a2f")
        self.tree.tag_configure("fail", foreground="#b00020")
        self.tree.tag_configure("active", foreground="#0b5fb3")
        self.tree.tag_configure("cancel", foreground="#777777")
        self.tree.bind("<Double-1>", self._open_selected)

        # overall
        overall = ttk.Frame(outer)
        overall.grid(row=5, column=0, sticky="ew", pady=(0, 8))
        self.overall = ttk.Progressbar(overall, mode="determinate", maximum=100)
        self.overall.pack(side="left", fill="x", expand=True)
        self.overall_label = ttk.Label(overall, text="0%", width=26, anchor="e")
        self.overall_label.pack(side="right", padx=(8, 0))

        # log
        log_frame = ttk.LabelFrame(outer, text="运行日志", padding=6)
        log_frame.grid(row=6, column=0, sticky="ew")
        self.log_text = tk.Text(log_frame, height=8, state="disabled", wrap="word")
        log_scroll = ttk.Scrollbar(log_frame, orient="vertical", command=self.log_text.yview)
        self.log_text.configure(yscrollcommand=log_scroll.set)
        self.log_text.pack(side="left", fill="both", expand=True)
        log_scroll.pack(side="right", fill="y")

    # -- settings / log --------------------------------------------------

    def _load_settings(self):
        try:
            data = json.loads(SETTINGS_FILE.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return
        if isinstance(data, dict):
            if data.get("dest"):
                self.dest_var.set(str(data["dest"]))
            if str(data.get("connections", "")).isdigit():
                self.conn_var.set(str(data["connections"]))
            self.adaptive_var.set(bool(data.get("adaptive", False)))
            if data.get("limit") in RATE_CHOICES:
                self.limit_var.set(data["limit"])
            self.overwrite_var.set(bool(data.get("overwrite", False)))

    def _save_settings(self):
        try:
            SETTINGS_DIR.mkdir(parents=True, exist_ok=True)
            payload = {
                "dest": self.dest_var.get().strip(),
                "connections": self.conn_var.get().strip(),
                "adaptive": bool(self.adaptive_var.get()),
                "limit": self.limit_var.get().strip(),
                "overwrite": bool(self.overwrite_var.get()),
            }
            SETTINGS_FILE.write_text(json.dumps(payload, ensure_ascii=False, indent=2),
                                     encoding="utf-8")
        except OSError:
            pass

    def _append_log(self, message):
        stamp = datetime.now().strftime("%H:%M:%S")
        self.log_text.configure(state="normal")
        self.log_text.insert("end", "[%s] %s\n" % (stamp, message))
        lines = int(self.log_text.index("end-1c").split(".")[0])
        if lines > 1500:
            self.log_text.delete("1.0", "200.0")
        self.log_text.see("end")
        self.log_text.configure(state="disabled")
        disk_log(message)

    def _log(self, message):
        self._append_log(message)

    def _report_exception(self, exc_type, exc_value, exc_tb):
        detail = "".join(traceback.format_exception(exc_type, exc_value, exc_tb))
        disk_log(detail)
        try:
            self._append_log("界面异常：%s" % exc_value)
        except Exception:
            pass

    # -- actions ---------------------------------------------------------

    def _browse_dest(self):
        chosen = filedialog.askdirectory(initialdir=self.dest_var.get() or str(Path.home()))
        if chosen:
            self.dest_var.set(os.path.normpath(chosen))

    def _paste_clipboard(self):
        try:
            text = self.root.clipboard_get()
        except tk.TclError:
            return
        current = self.url_text.get("1.0", "end").strip()
        if current:
            self.url_text.insert("end", "\n")
        self.url_text.insert("end", text)

    def _open_dest(self):
        dest = os.path.expanduser(self.dest_var.get().strip() or str(Path.home() / "Downloads"))
        try:
            os.makedirs(dest, exist_ok=True)
            os.startfile(dest)
        except OSError as exc:
            messagebox.showerror("无法打开目录", str(exc))

    def _open_selected(self, event=None):
        selection = self.tree.selection()
        if not selection:
            return
        job = self.job_by_row.get(selection[0])
        if not job:
            return
        if job.path and os.path.isfile(job.path):
            try:
                os.startfile(job.path)
                return
            except OSError:
                pass
        self._open_dest()

    def _clear_jobs(self):
        if self.running:
            messagebox.showinfo("正在下载", "请先等待当前任务完成或点击取消。")
            return
        for row in self.tree.get_children():
            self.tree.delete(row)
        self.jobs = []
        self.job_by_row = {}
        self.overall.configure(value=0)
        self.overall_label.configure(text="0%")
        self.status_var.set("就绪")

    def _validate_and_collect(self):
        if self.downloader is None:
            raise ValueError("未找到 download.py。请先安装 multithread-download 技能，"
                             "或设置环境变量 MTD_DOWNLOADER 指向脚本。")
        urls, rejected = parse_urls(self.url_text.get("1.0", "end"))
        if not urls:
            raise ValueError("请输入至少一个 http(s) 链接。")
        if rejected:
            self._append_log("忽略无法识别的输入：%s" % ", ".join(rejected[:5]))
        dest = os.path.expanduser(self.dest_var.get().strip() or str(Path.home() / "Downloads"))
        os.makedirs(dest, exist_ok=True)
        self.dest_var.set(os.path.normpath(dest))
        connections = int(self.conn_var.get().strip())
        if not 1 <= connections <= 32:
            raise ValueError("连接数必须在 1 到 32 之间。")
        sha256 = self.sha_var.get().strip().lower()
        if sha256:
            if len(urls) != 1:
                raise ValueError("SHA-256 只能用于单个链接；批量任务请留空。")
            if not SHA_RE.fullmatch(sha256):
                raise ValueError("SHA-256 必须是 64 位十六进制字符。")
        headers = parse_headers(self.headers_text.get("1.0", "end"))
        rate = parse_rate(self.limit_var.get().strip())
        overwrite = bool(self.overwrite_var.get())
        if overwrite and len(urls) > 1:
            if not messagebox.askyesno(
                    "覆盖已有文件",
                    "批量任务中已存在的文件也会被重新下载并替换，继续吗？"):
                return None
        options = {
            "python": console_python(),
            "connections": connections,
            "adaptive": bool(self.adaptive_var.get()),
            "rate": rate,
            "sha256": sha256,
            "overwrite": overwrite,
            "headers": headers,
        }
        return urls, dest, options

    def _start(self):
        if self.running:
            return
        try:
            collected = self._validate_and_collect()
        except (ValueError, OSError) as exc:
            messagebox.showerror("无法开始", str(exc))
            return
        if collected is None:
            return
        urls, dest, options = collected
        for row in self.tree.get_children():
            self.tree.delete(row)
        self.jobs = []
        self.job_by_row = {}
        for index, url in enumerate(urls, 1):
            row = "job%d" % index
            self.tree.insert("", "end", iid=row, values=(
                index, display_name(url), "等待", "-", "-", "-", "-"))
            job = Job(index, url, row)
            self.jobs.append(job)
            self.job_by_row[row] = job
        self.running = True
        self.cancel_event.clear()
        self.start_btn.configure(state="disabled")
        self.cancel_btn.configure(state="normal")
        self.status_var.set("下载中…")
        self.overall.configure(value=0)
        self.overall_label.configure(text="0%")
        self._append_log("开始 %d 个任务 → %s" % (len(urls), dest))
        self._append_log("参数：连接数=%d 自适应=%s 限速=%s 覆盖=%s" % (
            options["connections"], "开" if options["adaptive"] else "关",
            options["rate"] if options["rate"] != "0" else "不限速",
            "开" if options["overwrite"] else "关"))
        self._save_settings()
        self.worker = threading.Thread(target=self._worker, args=(list(self.jobs), dest, options),
                                       daemon=True)
        self.worker.start()

    def _cancel(self):
        if not self.running:
            return
        self.cancel_event.set()
        self.cancel_btn.configure(state="disabled")
        self.status_var.set("正在取消…")
        self._append_log("用户请求取消；中断的任务保留 .part 状态，重新开始可续传。")

    # -- worker ----------------------------------------------------------

    def _worker(self, jobs, dest, options):
        try:
            for job in jobs:
                if self.cancel_event.is_set():
                    self._post("skipped", job)
                    continue
                self._post("status", job, "下载中", "active")
                command = build_command(self.downloader, job.url, dest, options)
                self._post("log", "开始 #%d：%s" % (job.index, job.url))
                try:
                    proc = subprocess.Popen(
                        command,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                        encoding="utf-8",
                        errors="replace",
                        creationflags=CREATE_NO_WINDOW,
                    )
                except OSError as exc:
                    self._post("failed", job, {"code": "spawn_error", "message": str(exc)}, "")
                    continue
                job.proc = proc
                last_time = time.monotonic()
                last_done = 0
                speed = 0.0
                canceled = False
                while True:
                    returncode = proc.poll()
                    if self.cancel_event.is_set() and returncode is None:
                        canceled = True
                        try:
                            proc.terminate()
                        except OSError:
                            pass
                        try:
                            proc.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                        break
                    info = find_state(dest, job.url)
                    if info is not None:
                        path, done, total = info
                        job.path = path
                        job.done = done
                        job.total = total
                        now = time.monotonic()
                        elapsed = now - last_time
                        if elapsed >= 0.25:
                            instant = max(0.0, (done - last_done) / elapsed)
                            speed = instant if speed <= 0 else speed * 0.65 + instant * 0.35
                            last_time = now
                            last_done = done
                        self._post("progress", job, done, total, speed, path)
                    if returncode is not None:
                        break
                    time.sleep(0.25)
                stdout, stderr = proc.communicate(timeout=15)
                if canceled:
                    self._post("canceled", job, job.path)
                    break
                document = parse_final_json(stdout)
                if document and document.get("ok"):
                    self._post("done", job, document)
                else:
                    error = (document or {}).get("error") or {
                        "code": "download_failed",
                        "message": (stderr or stdout or "下载失败").strip()[-800:],
                    }
                    self._post("failed", job, error, stderr)
            if self.cancel_event.is_set():
                for job in jobs:
                    if not job.finished:
                        self._post("skipped", job)
        except Exception:
            disk_log(traceback.format_exc())
            self._post("log", "后台异常：%s" % traceback.format_exc().splitlines()[-1])
        finally:
            self._post("finished")

    # -- events ----------------------------------------------------------

    def _post(self, kind, *payload):
        self.events.put((kind,) + payload)

    def _poll_events(self):
        try:
            while True:
                event = self.events.get_nowait()
                try:
                    self._handle_event(event)
                except Exception:
                    disk_log(traceback.format_exc())
        except queue.Empty:
            pass
        self.root.after(100, self._poll_events)

    def _row_values(self, job):
        if job.total:
            pct = min(100.0, 100.0 * job.done / job.total) if job.total else 0.0
            progress = "%.1f%%" % pct
            done = "%s / %s" % (format_bytes(job.done), format_bytes(job.total))
        else:
            progress = "%s" % format_bytes(job.done) if job.done else "-"
            done = format_bytes(job.done) if job.done else "-"
        speed = format_speed(job.speed) if job.speed else "-"
        return (job.index, display_name(job.url) if not job.path else os.path.basename(job.path),
                job.status, progress, done, speed, job.path or "-")

    def _refresh_row(self, job, tag=None):
        if not self.tree.exists(job.row):
            return
        self.tree.item(job.row, values=self._row_values(job), tags=(tag,) if tag else ())
        self._refresh_overall()

    def _refresh_overall(self):
        if not self.jobs:
            self.overall.configure(value=0)
            self.overall_label.configure(text="0%")
            return
        totals = [job.total for job in self.jobs if job.total]
        if totals:
            total = sum(totals)
            done = sum(min(job.done, job.total or job.done) for job in self.jobs)
            percent = min(100.0, 100.0 * done / total) if total else 0.0
            self.overall.configure(value=percent)
            self.overall_label.configure(text="%.1f%% · %s / %s" % (
                percent, format_bytes(done), format_bytes(total)))
        else:
            finished = sum(1 for job in self.jobs if job.finished)
            percent = 100.0 * finished / len(self.jobs)
            self.overall.configure(value=percent)
            self.overall_label.configure(text="%d / %d 个任务" % (finished, len(self.jobs)))

    def _handle_event(self, event):
        kind = event[0]
        if kind == "log":
            self._append_log(event[1])
            return
        job = event[1] if len(event) > 1 and isinstance(event[1], Job) else None
        if kind == "status":
            job.status = event[2]
            self._refresh_row(job, event[3])
        elif kind == "progress":
            _, _, done, total, speed, path = event
            job.done = done
            job.total = total
            job.speed = speed
            job.path = path
            job.status = "下载中"
            self._refresh_row(job, "active")
        elif kind == "done":
            document = event[2]
            status = document.get("status")
            job.status = {"downloaded": "完成", "resumed": "续传完成",
                          "already_exists": "已存在"}.get(status, "完成")
            job.done = int(document.get("bytes") or job.done or 0)
            job.total = document.get("total_bytes") or job.total
            job.speed = 0.0
            job.path = document.get("path") or job.path
            job.finished = True
            self._refresh_row(job, "exists" if status == "already_exists" else "done")
            self._append_log("#%d %s：%s（%s）" % (
                job.index, job.status, job.path or "-", format_bytes(job.done)))
            if document.get("sha256"):
                self._append_log("    SHA-256: %s" % document["sha256"])
        elif kind == "failed":
            error = event[2]
            job.status = "失败"
            job.finished = True
            job.speed = 0.0
            self._refresh_row(job, "fail")
            code = error.get("code", "error")
            message = error.get("message", "")
            self._append_log("#%d 失败 [%s] %s" % (job.index, code, message))
            stderr = event[3] if len(event) > 3 else ""
            if stderr:
                tail = [line for line in stderr.strip().splitlines() if line.strip()][-3:]
                for line in tail:
                    self._append_log("    " + line)
        elif kind == "canceled":
            job.status = "已取消（可续传）"
            job.finished = True
            job.speed = 0.0
            self._refresh_row(job, "cancel")
            self._append_log("#%d 已取消；重新开始同一链接可续传。" % job.index)
        elif kind == "skipped":
            job.status = "已跳过"
            job.finished = True
            self._refresh_row(job, "cancel")
        elif kind == "finished":
            self.running = False
            self.start_btn.configure(state="normal")
            self.cancel_btn.configure(state="disabled")
            finished = [job for job in self.jobs if job.finished]
            failed = [job for job in finished if job.status == "失败"]
            if self.cancel_event.is_set():
                self.status_var.set("已取消（部分任务可续传）")
            elif failed:
                self.status_var.set("完成：%d 成功，%d 失败" % (len(finished) - len(failed), len(failed)))
            else:
                self.status_var.set("全部完成（%d 个任务）" % len(finished))
            self._refresh_overall()
            self._append_log("队列结束：%d 个任务，%d 个失败。" % (len(finished), len(failed)))

    # -- lifecycle -------------------------------------------------------

    def _on_close(self):
        if self.running:
            if not messagebox.askyesno(
                    "退出下载器",
                    "下载仍在进行。退出会中断当前任务（已下载部分保留，可续传）。确定退出吗？"):
                return
            self.cancel_event.set()
            for job in self.jobs:
                proc = job.proc
                if proc is not None and proc.poll() is None:
                    try:
                        proc.terminate()
                    except OSError:
                        pass
        self._save_settings()
        self.root.destroy()


# ---------------------------------------------------------------------------
# self test / entry point


def self_test():
    urls, rejected = parse_urls("https://example.com/a.bin\n# comment\nftp://x\nhttps://example.com/b\n")
    assert urls == ["https://example.com/a.bin", "https://example.com/b"], urls
    assert rejected == ["ftp://x"], rejected
    assert parse_headers("Cookie: a=b\n\nX-Test: 1") == ["Cookie: a=b", "X-Test: 1"]
    assert parse_rate("2M") == "2M"
    assert parse_rate("不限速") == "0"
    assert format_bytes(1048576) == "1.0 MiB"
    command = build_command(Path("download.py"), "https://x/y", "D:/dl", {
        "python": "python", "connections": 8, "adaptive": True,
        "rate": "2M", "sha256": "a" * 64, "overwrite": True,
        "headers": ["Referer: https://x"],
    })
    assert "--adaptive" in command and "--limit-rate" in command
    assert "--sha256" in command and "--overwrite" in command
    assert "-H" in command
    with tempfile.TemporaryDirectory(prefix="mtd-ui-selftest-") as folder:
        state_path = Path(folder) / "demo.bin.part.json"
        state_path.write_text(json.dumps({
            "version": 1, "mode": "multi", "url": "https://x/y",
            "final_url": "https://x/y", "total_size": 100,
            "segments": [{"start": 0, "end": 50, "done": 10},
                         {"start": 50, "end": 100, "done": 20}],
        }), encoding="utf-8")
        found = find_state(folder, "https://x/y")
        assert found is not None, found
        path, done, total = found
        assert done == 30 and total == 100 and path.endswith("demo.bin"), found
        document = parse_final_json('noise\n{"ok": true, "status": "downloaded"}\n')
        assert document and document["status"] == "downloaded"
    enable_dpi_awareness()
    root = tk.Tk()
    root.withdraw()
    DownloaderApp(root)
    root.update_idletasks()
    root.destroy()
    print("SELF-TEST OK")


def integration_test():
    """End-to-end UI pipeline test against a local HTTP server."""
    import http.server

    payload = b"multithread-download UI integration test\n" * 20000

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def log_message(self, *args):
            pass
        def do_HEAD(self):
            self.send_response(200)
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Content-Type", "application/octet-stream")
            self.end_headers()
        def do_GET(self):
            if not self.path.startswith("/file"):
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Content-Type", "application/octet-stream")
            self.end_headers()
            try:
                self.wfile.write(payload)
            except (BrokenPipeError, ConnectionResetError, OSError):
                pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = "http://127.0.0.1:%d/file" % server.server_address[1]
    enable_dpi_awareness()
    root = tk.Tk()
    root.withdraw()
    app = DownloaderApp(root)
    folder = tempfile.mkdtemp(prefix="mtd-ui-integration-")
    try:
        app.url_text.insert("1.0", url)
        app.dest_var.set(folder)
        app.conn_var.set("2")
        app.limit_var.set("不限速")
        app._start()
        deadline = time.time() + 60
        while app.running and time.time() < deadline:
            root.update()
            time.sleep(0.05)
        root.update()
        assert app.jobs, "no job row created"
        job = app.jobs[0]
        assert job.status in ("完成", "续传完成", "已存在"), "bad status: %s" % job.status
        assert job.path and os.path.isfile(job.path), "output missing: %s" % job.path
        assert os.path.getsize(job.path) == len(payload), "size mismatch"
        print("INTEGRATION-TEST OK status=%s bytes=%d path=%s"
              % (job.status, len(payload), job.path))
    finally:
        app.cancel_event.set()
        try:
            root.destroy()
        except tk.TclError:
            pass
        server.shutdown()
        server.server_close()


def main():
    enable_dpi_awareness()
    try:
        root = tk.Tk()
        DownloaderApp(root)
        root.mainloop()
    except Exception:
        disk_log(traceback.format_exc())
        try:
            messagebox.showerror("启动失败", traceback.format_exc()[-1500:])
        except Exception:
            pass
        raise


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        self_test()
    elif "--integration-test" in sys.argv:
        integration_test()
    else:
        main()
