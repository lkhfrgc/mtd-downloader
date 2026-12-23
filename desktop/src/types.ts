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
  queueId: string;
  position: number;
  autoCategory: boolean;
  categoryId?: string | null;
  pauseReason?: string | null;
  attempts: number;
  retryAt?: string | null;
  /** UI-only snapshot of the latest live plan; never persisted on TaskRecord. */
  segmentProgress?: SegmentProgress[];
}

export interface SegmentProgress {
  start: number;
  end: number;
  done: number;
}

export interface TaskProgress {
  id: string;
  bytes: number;
  totalBytes?: number | null;
  speedBps: number;
  activeConnections: number;
  connections: number;
  segmentProgress: SegmentProgress[];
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
  autoSort: boolean;
  clipboardWatch: boolean;
  browserCapture: boolean;
  retryEnabled: boolean;
  retryMaxAttempts: number;
  retryBaseDelaySecs: number;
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
  queueId?: string | null;
  autoCategory?: boolean | null;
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

export type CompletionAction = "none" | "open_file" | "open_folder";

export interface Queue {
  id: string;
  name: string;
  sortOrder: number;
  concurrency: number;
  paused: boolean;
  scheduleEnabled: boolean;
  scheduleStartMinute: number;
  scheduleEndMinute: number;
  scheduleDays: number[];
  completionAction: CompletionAction;
  directory?: string | null;
}

export interface Category {
  id: string;
  name: string;
  directory: string;
  extensions: string[];
}
