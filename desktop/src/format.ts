import type { TaskRecord, TaskStatus } from "./types";

export function formatBytes(bytes: number | null | undefined, digits = 1): string {
  if (bytes == null || !Number.isFinite(bytes)) return "—";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index += 1;
  }
  return `${value.toFixed(value >= 100 ? 0 : digits)} ${units[index]}`;
}

export function formatSpeed(bytesPerSecond: number): string {
  return bytesPerSecond > 0 ? `${formatBytes(bytesPerSecond)}/s` : "—";
}

export function formatPercent(task: TaskRecord): number {
  if (task.status === "completed") return 100;
  if (!task.totalBytes || task.totalBytes <= 0) return 0;
  return Math.max(0, Math.min(100, (task.bytes / task.totalBytes) * 100));
}

export function formatEta(task: TaskRecord): string | null {
  if (
    task.status !== "downloading" ||
    !task.totalBytes ||
    task.speedBps <= 0 ||
    task.bytes >= task.totalBytes
  ) {
    return null;
  }
  const seconds = Math.max(1, Math.ceil((task.totalBytes - task.bytes) / task.speedBps));
  if (seconds < 60) return `约 ${seconds} 秒`;
  if (seconds < 3600) return `约 ${Math.ceil(seconds / 60)} 分钟`;
  return `约 ${(seconds / 3600).toFixed(1)} 小时`;
}

export const statusLabel: Record<TaskStatus, string> = {
  queued: "排队中",
  downloading: "下载中",
  pausing: "正在暂停",
  paused: "已暂停",
  verifying: "校验中",
  finalizing: "正在完成",
  completed: "已完成",
  failed: "下载失败",
};

export function hostOf(url: string): string {
  try {
    return new URL(url).hostname.replace(/^www\./, "");
  } catch {
    return "未知来源";
  }
}

export function baseNameOf(url: string): string {
  try {
    const segment = new URL(url).pathname.split("/").filter(Boolean).pop();
    return segment ? decodeURIComponent(segment) : "下载文件";
  } catch {
    return "下载文件";
  }
}

const extensionKinds: Record<string, { label: string; tone: string }> = {
  zip: { label: "ZIP", tone: "archive" },
  "7z": { label: "7Z", tone: "archive" },
  rar: { label: "RAR", tone: "archive" },
  gz: { label: "GZ", tone: "archive" },
  xz: { label: "XZ", tone: "archive" },
  tar: { label: "TAR", tone: "archive" },
  iso: { label: "ISO", tone: "disc" },
  img: { label: "IMG", tone: "disc" },
  exe: { label: "EXE", tone: "app" },
  msi: { label: "MSI", tone: "app" },
  apk: { label: "APK", tone: "app" },
  pdf: { label: "PDF", tone: "doc" },
  doc: { label: "DOC", tone: "doc" },
  docx: { label: "DOC", tone: "doc" },
  xls: { label: "XLS", tone: "sheet" },
  xlsx: { label: "XLS", tone: "sheet" },
  ppt: { label: "PPT", tone: "slides" },
  pptx: { label: "PPT", tone: "slides" },
  mp4: { label: "MP4", tone: "video" },
  mkv: { label: "MKV", tone: "video" },
  mov: { label: "MOV", tone: "video" },
  mp3: { label: "MP3", tone: "audio" },
  flac: { label: "FLAC", tone: "audio" },
  wav: { label: "WAV", tone: "audio" },
  png: { label: "PNG", tone: "image" },
  jpg: { label: "JPG", tone: "image" },
  jpeg: { label: "JPG", tone: "image" },
  webp: { label: "WEBP", tone: "image" },
  svg: { label: "SVG", tone: "image" },
  bin: { label: "BIN", tone: "data" },
  safetensors: { label: "AI", tone: "data" },
  pt: { label: "PT", tone: "data" },
  pth: { label: "PT", tone: "data" },
  txt: { label: "TXT", tone: "doc" },
  md: { label: "MD", tone: "doc" },
  json: { label: "JSON", tone: "code" },
  csv: { label: "CSV", tone: "sheet" },
};

export function fileKind(name: string): { label: string; tone: string } {
  const clean = name.split("?")[0];
  const dot = clean.lastIndexOf(".");
  if (dot < 0) return { label: "FILE", tone: "data" };
  const extension = clean.slice(dot + 1).toLowerCase();
  return extensionKinds[extension] ?? {
    label: extension.slice(0, 4).toUpperCase() || "FILE",
    tone: "data",
  };
}

export function formatTime(iso: string | null | undefined): string {
  if (!iso) return "—";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "—";
  return date.toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}
