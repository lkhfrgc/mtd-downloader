export type TaskStatus =
  | "queued"
  | "downloading"
  | "pausing"
  | "paused"
  | "verifying"
  | "finalizing"
  | "completed"
  | "failed";

export type ConflictPolicy = "error" | "overwrite" | "rename" | "skip";

export interface ErrorInfo {
  code: string;
  message: string;
  hint?: string | null;
}

export interface TaskRecord {
  id: string;
  url: string;
  name: string;
  directory: string;
  path?: string | null;
  fileName?: string | null;
  status: TaskStatus;
  bytes: number;
  totalBytes?: number | null;
  speedBps: number;
  connections: number;
  activeConnections: number;
  adaptive: boolean;
  limitRate: number;
  overwrite: boolean;
  conflict: ConflictPolicy;
  hasHeaders: boolean;
  sha256?: string | null;
  error?: ErrorInfo | null;
  createdAt: string;
  updatedAt: string;
  completedAt?: string | null;
  resumedFromBytes?: number;
}

export interface TaskProgress {
  id: string;
  bytes: number;
  totalBytes?: number | null;
  speedBps: number;
  activeConnections: number;
  connections: number;
}

export interface Settings {
  downloadDir: string;
  defaultConnections: number;
  adaptive: boolean;
  maxConcurrent: number;
  globalRateLimit: number;
  closeToTray: boolean;
  notifications: boolean;
  defaultConflict: ConflictPolicy;
  autoResume: boolean;
}

export interface AddTasksRequest {
  urls: string[];
  directory: string;
  connections?: number | null;
  adaptive?: boolean | null;
  limitRate?: number | null;
  overwrite?: boolean | null;
  conflict?: ConflictPolicy | null;
  headers?: string | null;
  sha256?: string | null;
}

export interface ProbeView {
  url: string;
  finalUrl: string;
  filename: string;
  totalSize?: number | null;
  supportsRange: boolean;
  warnings: string[];
}

export type View = "all" | "active" | "paused" | "completed" | "failed";
