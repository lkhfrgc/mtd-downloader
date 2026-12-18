import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, messageOf, subscribeToEvents } from "./api";
import { AddDialog } from "./AddDialog";
import { formatBytes, formatPercent, formatSpeed } from "./format";
import { Icon, type IconName } from "./icons";
import { Modal } from "./Modal";
import { SettingsDialog } from "./SettingsDialog";
import { TaskCard, type TaskAction } from "./TaskCard";
import type {
  Settings,
  TaskProgress,
  TaskRecord,
  View,
} from "./types";

const filters: { id: View; label: string; icon: IconName }[] = [
  { id: "all", label: "全部任务", icon: "all" },
  { id: "active", label: "下载中", icon: "active" },
  { id: "paused", label: "已暂停", icon: "paused" },
  { id: "completed", label: "已完成", icon: "check" },
  { id: "failed", label: "下载失败", icon: "warning" },
];

const viewTitles: Record<View, string> = {
  all: "全部任务",
  active: "正在处理",
  paused: "已暂停",
  completed: "已完成",
  failed: "需要关注",
};

const emptyCopy: Record<
  View,
  { title: string; body: string; icon: IconName }
> = {
  all: {
    title: "这里还没有任务",
    body: "新建一个下载，或者换个筛选条件看看。",
    icon: "box",
  },
  active: {
    title: "目前没有正在下载的任务",
    body: "队列正在休息。新建下载或继续一个已暂停的任务。",
    icon: "active",
  },
  paused: {
    title: "没有已暂停的任务",
    body: "暂停任务后，断点会保存在本机，随时可以接着下载。",
    icon: "paused",
  },
  completed: {
    title: "还没有完成的任务",
    body: "下载完成、校验通过的文件会出现在这里。",
    icon: "check",
  },
  failed: {
    title: "没有失败的任务",
    body: "一切正常。如果网络出错，这里会说明原因和下一步。",
    icon: "warning",
  },
};

const activeStates = new Set([
  "queued",
  "downloading",
  "pausing",
  "verifying",
  "finalizing",
]);

function inView(task: TaskRecord, view: View): boolean {
  if (view === "all") return true;
  if (view === "active") return activeStates.has(task.status);
  return task.status === view;
}

function dateLabel(): string {
  return new Intl.DateTimeFormat("zh-CN", {
    month: "long",
    day: "numeric",
    weekday: "long",
  }).format(new Date());
}

function greeting(): string {
  const hour = new Date().getHours();
  if (hour < 5) return "夜深了";
  if (hour < 12) return "上午好";
  if (hour < 18) return "下午好";
  return "晚上好";
}

export default function App() {
  const [tasks, setTasks] = useState<TaskRecord[]>([]);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [progress, setProgress] = useState<Record<string, TaskProgress>>({});
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [view, setView] = useState<View>("all");
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<"newest" | "name" | "progress">("newest");
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [bulkBusy, setBulkBusy] = useState(false);
  const [addOpen, setAddOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [removeTarget, setRemoveTarget] = useState<TaskRecord | null>(null);
  const [removePartial, setRemovePartial] = useState(false);
  const [removePending, setRemovePending] = useState(false);
  const [toast, setToast] = useState<{ id: number; message: string } | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const toastId = useRef(0);

  const showToast = useCallback((message: string) => {
    toastId.current += 1;
    setToast({ id: toastId.current, message });
  }, []);

  const load = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const [nextTasks, nextSettings] = await Promise.all([
        api.listTasks(),
        api.getSettings(),
      ]);
      setTasks(nextTasks);
      setSettings(nextSettings);
    } catch (failure) {
      setLoadError(messageOf(failure));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    let disposed = false;
    let unsubscribe: (() => void) | undefined;
    void (async () => {
      try {
        const stop = await subscribeToEvents({
          updated: (task) => {
            if (disposed) return;
            setProgress((previous) => {
              const next = { ...previous };
              delete next[task.id];
              return next;
            });
            setTasks((previous) => {
              const exists = previous.some((item) => item.id === task.id);
              return exists
                ? previous.map((item) => (item.id === task.id ? task : item))
                : [task, ...previous];
            });
          },
          removed: (id) => {
            if (disposed) return;
            setTasks((previous) => previous.filter((item) => item.id !== id));
            setExpanded((previous) => {
              if (!previous.has(id)) return previous;
              const next = new Set(previous);
              next.delete(id);
              return next;
            });
            setProgress((previous) => {
              const next = { ...previous };
              delete next[id];
              return next;
            });
          },
          progress: (nextProgress) => {
            if (disposed) return;
            setProgress((previous) => ({
              ...previous,
              [nextProgress.id]: nextProgress,
            }));
          },
          toast: (message) => {
            if (!disposed) showToast(message);
          },
        });
        if (disposed) {
          stop();
          return;
        }
        unsubscribe = stop;
      } catch (failure) {
        if (!disposed) setLoadError(messageOf(failure));
      }
      if (!disposed) await load();
    })();
    return () => {
      disposed = true;
      unsubscribe?.();
    };
  }, [load, showToast]);

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), 3200);
    return () => window.clearTimeout(timer);
  }, [toast]);

  useEffect(() => {
    const handleKey = (event: KeyboardEvent) => {
      const mod = event.ctrlKey || event.metaKey;
      if (!mod) return;
      const key = event.key.toLowerCase();
      if (key === "n" && !addOpen && !settingsOpen && !removeTarget) {
        event.preventDefault();
        setAddOpen(true);
      }
      if (key === "f" && !addOpen && !settingsOpen && !removeTarget) {
        event.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  }, [addOpen, settingsOpen, removeTarget]);

  const displayedTasks = useMemo(
    () =>
      tasks.map((task) => {
        const live = progress[task.id];
        if (!live || task.status !== "downloading") return task;
        return {
          ...task,
          bytes: live.bytes,
          totalBytes: live.totalBytes ?? task.totalBytes,
          speedBps: live.speedBps,
          activeConnections: live.activeConnections,
        };
      }),
    [tasks, progress],
  );

  const counts = useMemo(() => {
    const result: Record<View, number> = {
      all: displayedTasks.length,
      active: 0,
      paused: 0,
      completed: 0,
      failed: 0,
    };
    for (const task of displayedTasks) {
      if (task.status === "paused") result.paused += 1;
      else if (task.status === "completed") result.completed += 1;
      else if (task.status === "failed") result.failed += 1;
      else result.active += 1;
    }
    return result;
  }, [displayedTasks]);

  const aggregateSpeed = useMemo(
    () =>
      displayedTasks
        .filter((task) => task.status === "downloading")
        .reduce((sum, task) => sum + task.speedBps, 0),
    [displayedTasks],
  );

  const visibleTasks = useMemo(() => {
    const needle = query.trim().toLocaleLowerCase();
    const filtered = displayedTasks.filter(
      (task) =>
        inView(task, view) &&
        (!needle ||
          task.name.toLocaleLowerCase().includes(needle) ||
          task.url.toLocaleLowerCase().includes(needle)),
    );
    return [...filtered].sort((left, right) => {
      if (sort === "name") return left.name.localeCompare(right.name, "zh-CN");
      if (sort === "progress") return formatPercent(right) - formatPercent(left);
      return (
        new Date(right.createdAt).getTime() - new Date(left.createdAt).getTime()
      );
    });
  }, [displayedTasks, query, sort, view]);

  const clearProgress = (id: string) => {
    setProgress((previous) => {
      const next = { ...previous };
      delete next[id];
      return next;
    });
  };

  const setTaskBusy = (id: string, value: boolean) => {
    setBusy((previous) => {
      const next = new Set(previous);
      if (value) next.add(id);
      else next.delete(id);
      return next;
    });
  };

  const act = async (task: TaskRecord, action: TaskAction) => {
    if (action === "remove") {
      setRemovePartial(false);
      setRemoveTarget(task);
      return;
    }
    if (busy.has(task.id)) return;
    setTaskBusy(task.id, true);
    try {
      if (action === "pause") {
        await api.pauseTask(task.id);
      } else if (action === "resume") {
        clearProgress(task.id);
        await api.resumeTask(task.id);
      } else if (action === "open") {
        await api.openTask(task.id);
      } else if (action === "reveal") {
        await api.revealTask(task.id);
      }
    } catch (failure) {
      showToast(messageOf(failure));
    } finally {
      setTaskBusy(task.id, false);
    }
  };

  const bulkAction = async (kind: "pause" | "resume") => {
    if (bulkBusy) return;
    setBulkBusy(true);
    try {
      if (kind === "pause") await api.pauseAll();
      else {
        setProgress({});
        await api.resumeAll();
      }
      showToast(kind === "pause" ? "已请求暂停活动任务" : "已继续所有已暂停任务");
    } catch (failure) {
      showToast(messageOf(failure));
    } finally {
      setBulkBusy(false);
    }
  };

  const confirmRemove = async () => {
    if (!removeTarget || removePending) return;
    setRemovePending(true);
    try {
      const deletePartial =
        removePartial && removeTarget.status !== "completed";
      await api.removeTask(removeTarget.id, deletePartial);
      setTasks((previous) =>
        previous.filter((task) => task.id !== removeTarget.id),
      );
      clearProgress(removeTarget.id);
      setRemoveTarget(null);
      showToast("任务已移除");
    } catch (failure) {
      showToast(messageOf(failure));
    } finally {
      setRemovePending(false);
    }
  };

  const clearCompleted = async () => {
    if (bulkBusy) return;
    setBulkBusy(true);
    try {
      const removed = await api.clearCompleted();
      setTasks((previous) =>
        previous.filter((task) => task.status !== "completed"),
      );
      showToast(removed > 0 ? `已清除 ${removed} 条完成记录` : "没有可清除的完成记录");
    } catch (failure) {
      showToast(messageOf(failure));
    } finally {
      setBulkBusy(false);
    }
  };

  const toggleExpanded = (id: string) => {
    setExpanded((previous) => {
      const next = new Set(previous);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const hasRunning = displayedTasks.some(
    (task) => task.status === "downloading" || task.status === "queued",
  );
  const hasPaused = displayedTasks.some((task) => task.status === "paused");
  const filterEmpty = emptyCopy[view];
  const isSearching = query.trim().length > 0;

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark" aria-hidden="true">
            <Icon name="download" size={23} strokeWidth={2.1} />
          </div>
          <div>
            <strong>MTD</strong>
            <span>多线程下载</span>
          </div>
        </div>

        <div className="sidebar-section-label">LIBRARY</div>
        <nav className="nav-list" aria-label="任务筛选">
          {filters.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`nav-item ${view === item.id ? "active" : ""}`}
              onClick={() => setView(item.id)}
              aria-current={view === item.id ? "page" : undefined}
            >
              <Icon name={item.icon} size={18} />
              <span>{item.label}</span>
              <span className="nav-count">{counts[item.id]}</span>
            </button>
          ))}
        </nav>

        <section className="pulse-card" aria-label="下载状态">
          <div className="pulse-card-head">
            <span>此刻</span>
            <span className={`pulse-indicator ${hasRunning ? "live" : ""}`}>
              <i />
              {hasRunning ? "运行中" : "空闲"}
            </span>
          </div>
          <div className="pulse-speed">{formatSpeed(aggregateSpeed)}</div>
          <div className="pulse-caption">
            {hasRunning
              ? `${counts.active} 个任务正在队列中`
              : counts.paused > 0
                ? `${counts.paused} 个任务等待继续`
                : "所有任务都处理好了"}
          </div>
          <div className={`pulse-bars ${hasRunning ? "live" : ""}`} aria-hidden="true">
            {[0, 1, 2, 3, 4, 5, 6, 7].map((bar) => (
              <span key={bar} style={{ animationDelay: `${bar * 0.09}s` }} />
            ))}
          </div>
          <div className="pulse-limit">
            <Icon name="gauge" size={14} />
            {settings && settings.globalRateLimit > 0
              ? `全局限速 ${formatBytes(settings.globalRateLimit)}/s`
              : "全局限速 不限"}
          </div>
        </section>

        <div className="sidebar-spacer" />
        <button
          type="button"
          className="nav-item settings-link"
          onClick={() => setSettingsOpen(true)}
        >
          <Icon name="settings" size={18} />
          <span>设置</span>
        </button>
        <div className="sidebar-foot">
          <span className="foot-dot" aria-hidden="true" />
          <span>独立桌面应用</span>
          <span>v2.0.0</span>
        </div>
      </aside>

      <main className="workspace">
        <header className="page-head">
          <div>
            <div className="eyebrow">
              {greeting()} · {dateLabel()}
            </div>
            <h1>下载，从容一点。</h1>
            <p className="page-lead">
              把链接放进队列，暂停、续传、校验和落盘都由它照看。
            </p>
          </div>
          <div className="page-actions">
            <button
              type="button"
              className="button secondary icon-label-button"
              onClick={() => setSettingsOpen(true)}
              aria-label="打开设置"
            >
              <Icon name="settings" size={17} />
              <span>设置</span>
            </button>
            <button
              type="button"
              className="button primary new-download-button"
              onClick={() => setAddOpen(true)}
            >
              <Icon name="plus" size={18} strokeWidth={2.2} />
              新建下载
              <kbd>Ctrl N</kbd>
            </button>
          </div>
        </header>

        {loading ? (
          <div className="loading-layout" aria-label="正在载入任务">
            <div className="skeleton skeleton-title" />
            <div className="skeleton skeleton-toolbar" />
            <div className="skeleton skeleton-card" />
            <div className="skeleton skeleton-card" />
            <div className="skeleton skeleton-card" />
          </div>
        ) : loadError ? (
          <div className="state-panel error-panel" role="alert">
            <div className="state-icon danger">
              <Icon name="warning" size={28} />
            </div>
            <h2>应用没有成功载入</h2>
            <p>{loadError}</p>
            <button type="button" className="button primary" onClick={() => void load()}>
              <Icon name="refresh" size={17} />
              再试一次
            </button>
          </div>
        ) : tasks.length === 0 ? (
          <section className="empty-hero">
            <div className="hero-orbit" aria-hidden="true">
              <span className="orbit orbit-one" />
              <span className="orbit orbit-two" />
              <span className="orbit-core">
                <Icon name="download" size={44} strokeWidth={1.5} />
              </span>
              <span className="orbit-dot dot-one" />
              <span className="orbit-dot dot-two" />
            </div>
            <div className="eyebrow">READY WHEN YOU ARE</div>
            <h2>把第一个链接放进队列</h2>
            <p>
              多个连接一起下载，断点安全保存，校验通过后才写入正式文件。
              不需要浏览器，也不需要守着进度条。
            </p>
            <div className="hero-actions">
              <button
                type="button"
                className="button primary large"
                onClick={() => setAddOpen(true)}
              >
                <Icon name="plus" size={19} strokeWidth={2.2} />
                新建第一个下载
              </button>
              <button
                type="button"
                className="button secondary large"
                onClick={() => {
                  if (settings) void api.openDirectory(settings.downloadDir).catch((e) => showToast(messageOf(e)));
                }}
              >
                <Icon name="folder" size={18} />
                打开下载文件夹
              </button>
            </div>
            <div className="hero-features">
              <span>
                <Icon name="active" size={16} />
                多线程加速
              </span>
              <span>
                <Icon name="paused" size={16} />
                暂停与续传
              </span>
              <span>
                <Icon name="shield" size={16} />
                校验后落盘
              </span>
            </div>
            <div className="hero-shortcuts">
              <span>
                <kbd>Ctrl N</kbd> 新建下载
              </span>
              <span>
                <kbd>Ctrl F</kbd> 搜索任务
              </span>
              <span>数据只保存在这台电脑上</span>
            </div>
          </section>
        ) : (
          <>
            <section className="queue-head" aria-label="任务列表工具栏">
              <div className="queue-title">
                <div className="queue-title-line">
                  <h2>{viewTitles[view]}</h2>
                  <span className="count-badge">{counts[view]}</span>
                </div>
                <p>
                  {hasRunning
                    ? `${counts.active} 个活动任务${aggregateSpeed > 0 ? ` · 合计 ${formatSpeed(aggregateSpeed)}` : ""}`
                    : counts.paused > 0
                      ? `${counts.paused} 个任务已保存断点`
                      : counts.failed > 0
                        ? `${counts.failed} 个任务需要处理`
                        : "队列已处理完毕"}
                </p>
              </div>
              <div className="queue-tools">
                {hasRunning && (
                  <button
                    type="button"
                    className="button ghost compact"
                    onClick={() => void bulkAction("pause")}
                    disabled={bulkBusy}
                  >
                    <Icon name="pause" size={15} />
                    全部暂停
                  </button>
                )}
                {hasPaused && (
                  <button
                    type="button"
                    className="button ghost compact"
                    onClick={() => void bulkAction("resume")}
                    disabled={bulkBusy}
                  >
                    <Icon name="play" size={15} />
                    全部继续
                  </button>
                )}
                {view === "completed" && counts.completed > 0 && (
                  <button
                    type="button"
                    className="button ghost compact"
                    onClick={() => void clearCompleted()}
                    disabled={bulkBusy}
                  >
                    <Icon name="trash" size={15} />
                    清除记录
                  </button>
                )}
                <label className="search-box">
                  <span className="sr-only">搜索任务</span>
                  <Icon name="search" size={17} />
                  <input
                    ref={searchRef}
                    type="search"
                    value={query}
                    placeholder="搜索文件名或链接"
                    onChange={(event) => setQuery(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === "Escape") {
                        setQuery("");
                        searchRef.current?.blur();
                      }
                    }}
                  />
                  {query && (
                    <button
                      type="button"
                      className="search-clear"
                      onClick={() => setQuery("")}
                      aria-label="清除搜索"
                    >
                      <Icon name="close" size={14} />
                    </button>
                  )}
                </label>
                <label className="sort-box">
                  <span className="sr-only">排序方式</span>
                  <select value={sort} onChange={(event) => setSort(event.target.value as typeof sort)}>
                    <option value="newest">最新加入</option>
                    <option value="name">按名称</option>
                    <option value="progress">按进度</option>
                  </select>
                  <Icon name="chevron" size={14} />
                </label>
              </div>
            </section>

            {visibleTasks.length === 0 ? (
              <section className="state-panel compact-state">
                <div className="state-icon">
                  <Icon name={isSearching ? "search" : filterEmpty.icon} size={26} />
                </div>
                <h2>
                  {isSearching
                    ? `没有找到“${query.trim()}”`
                    : filterEmpty.title}
                </h2>
                <p>
                  {isSearching
                    ? "换一个文件名或链接片段试试，搜索不区分大小写。"
                    : filterEmpty.body}
                </p>
                {isSearching ? (
                  <button
                    type="button"
                    className="button secondary"
                    onClick={() => {
                      setQuery("");
                      searchRef.current?.focus();
                    }}
                  >
                    清除搜索
                  </button>
                ) : (
                  view !== "all" && (
                    <button
                      type="button"
                      className="button secondary"
                      onClick={() => setView("all")}
                    >
                      查看全部任务
                    </button>
                  )
                )}
              </section>
            ) : (
              <section className="task-list" aria-label="下载任务列表">
                {visibleTasks.map((task) => (
                  <TaskCard
                    key={task.id}
                    task={task}
                    expanded={expanded.has(task.id)}
                    busy={busy.has(task.id)}
                    onToggle={() => toggleExpanded(task.id)}
                    onAction={(action) => void act(task, action)}
                    onToast={showToast}
                  />
                ))}
              </section>
            )}
          </>
        )}
      </main>

      {addOpen && settings && (
        <AddDialog
          settings={settings}
          onClose={() => setAddOpen(false)}
          onAdded={(added) =>
            setTasks((previous) => {
              const known = new Set(previous.map((task) => task.id));
              return [...added.filter((task) => !known.has(task.id)), ...previous];
            })
          }
          onToast={showToast}
        />
      )}

      {settingsOpen && settings && (
        <SettingsDialog
          settings={settings}
          onClose={() => setSettingsOpen(false)}
          onSaved={setSettings}
          onToast={showToast}
        />
      )}

      {removeTarget && (
        <Modal
          eyebrow="REMOVE TASK"
          title={
            removeTarget.status === "completed"
              ? "从列表中移除这条记录？"
              : `移除「${removeTarget.name}」？`
          }
          description={
            removeTarget.status === "completed"
              ? "只移除任务记录。已经下载到本地的文件不会被删除。"
              : "仍在进行的传输会先安全停止。之后可以重新添加同一链接继续。"
          }
          onClose={() => {
            if (!removePending) setRemoveTarget(null);
          }}
          size="small"
          footer={
            <>
              <div className="modal-foot-note">原文件永远由你掌控</div>
              <button
                type="button"
                className="button secondary"
                disabled={removePending}
                onClick={() => setRemoveTarget(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="button danger-button"
                disabled={removePending}
                onClick={() => void confirmRemove()}
              >
                {removePending ? "正在移除…" : "确认移除"}
              </button>
            </>
          }
        >
          {removeTarget.status !== "completed" && (
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={removePartial}
                onChange={(event) => setRemovePartial(event.target.checked)}
              />
              <span>
                <strong>同时删除未完成的临时文件</strong>
                <small>
                  {removeTarget.status === "failed" || removeTarget.status === "paused"
                    ? "删除 .part 文件与断点状态后，下次需要从头下载。"
                    : "会放弃当前进度与断点；仍需重新从头下载。"}
                </small>
              </span>
            </label>
          )}
        </Modal>
      )}

      {toast && (
        <div className="toast" key={toast.id} role="status" aria-live="polite">
          <Icon name="check" size={17} />
          {toast.message}
        </div>
      )}
    </div>
  );
}
