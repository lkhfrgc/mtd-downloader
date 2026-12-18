import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AddTasksRequest,
  ProbeView,
  Settings,
  TaskProgress,
  TaskRecord,
} from "./types";

export function messageOf(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  if (error && typeof error === "object" && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return "发生了未知错误，请稍后重试。";
}

export const api = {
  listTasks: () => invoke<TaskRecord[]>("list_tasks"),
  getSettings: () => invoke<Settings>("get_settings"),
  updateSettings: (settings: Settings) =>
    invoke<Settings>("update_settings", { settings }),
  addTasks: (request: AddTasksRequest) =>
    invoke<TaskRecord[]>("add_tasks", { request }),
  pauseTask: (id: string) => invoke<void>("pause_task", { id }),
  resumeTask: (id: string) => invoke<void>("resume_task", { id }),
  removeTask: (id: string, deletePartial: boolean) =>
    invoke<boolean>("remove_task", { id, deletePartial }),
  retryTask: (id: string) => invoke<void>("resume_task", { id }),
  pauseAll: () => invoke<void>("pause_all"),
  resumeAll: () => invoke<void>("resume_all"),
  openTask: (id: string) => invoke<void>("open_task", { id }),
  revealTask: (id: string) => invoke<void>("reveal_task", { id }),
  openDirectory: (path: string) => invoke<void>("open_directory", { path }),
  clearCompleted: () => invoke<number>("clear_completed"),
  probeUrl: (url: string) => invoke<ProbeView>("probe_url", { url }),
};

export async function subscribeToEvents(handlers: {
  updated: (task: TaskRecord) => void;
  removed: (id: string) => void;
  progress: (progress: TaskProgress) => void;
  toast: (message: string) => void;
}): Promise<() => void> {
  const unlisteners: UnlistenFn[] = await Promise.all([
    listen<TaskRecord>("task-updated", (event) => handlers.updated(event.payload)),
    listen<{ id: string }>("task-removed", (event) =>
      handlers.removed(event.payload.id),
    ),
    listen<TaskProgress>("task-progress", (event) =>
      handlers.progress(event.payload),
    ),
    listen<{ message: string }>("app-toast", (event) =>
      handlers.toast(event.payload.message),
    ),
  ]);
  return () => unlisteners.forEach((unlisten) => unlisten());
}
