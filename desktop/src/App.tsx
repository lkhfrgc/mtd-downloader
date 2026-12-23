import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, messageOf, subscribeToEvents } from "./api";
import { AddDialog } from "./AddDialog";
import { QueueDialog } from "./QueueDialog";
import { formatBytes, formatPercent, formatSpeed } from "./format";
import { Icon, type IconName } from "./icons";
import { Modal } from "./Modal";
import { SettingsDialog } from "./SettingsDialog";
import { TaskCard, type TaskAction } from "./TaskCard";
import {
  ALL_GROUP_FILTER,
  UNCATEGORIZED_GROUP,
  categoryCounts,
  categoryGroupId,
  groupTasksByCategory,
  manualReorderEnabled,
  taskMatchesGroup,
  taskMatchesSearch,
  type TaskSort,
} from "./taskView";
import type {
  Category,
  Queue,
  Settings,
  TaskProgress,
  TaskRecord,
  View,
} from "./types";

const filters: { id: View; label: string }[] = [
  { id: "all", label: "全部任务" },
  { id: "active", label: "进行中" },
  { id: "paused", label: "已暂停" },
  { id: "completed", label: "已完成" },
  { id: "failed", label: "失败" },
];

const viewTitles: Record<View, string> = {
  all: "全部任务",
  active: "进行中的任务",
  paused: "已暂停",
  completed: "已完成",
  failed: "下载失败",
};

const emptyCopy: Record<View, { title: string; body: string; icon: IconName }> = {
  all: {
    title: "还没有下载任务",
    body: "粘贴一个或多个 HTTP(S) 链接，剩下的交给队列。",
    icon: "download",
  },
  active: {
    title: "当前没有进行中的任务",
    body: "新建一个下载，或继续已暂停的任务。",
    icon: "active",
  },
  paused: {
    title: "没有已暂停的任务",
    body: "暂停后的任务会保留在本机，随时可以从断点继续。",
    icon: "paused",
  },
  completed: {
    title: "还没有完成的任务",
    body: "下载并校验完成的文件会出现在这里。",
    icon: "check",
  },
  failed: {
    title: "没有失败的任务",
    body: "下载失败时会在这里说明原因和下一步。",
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

const GROUP_VIEW_STORAGE_KEY = "mtd.tasks.groupByCategory";

function initialGroupByCategory(): boolean {
  try {
    return window.localStorage.getItem(GROUP_VIEW_STORAGE_KEY) !== "0";
  } catch {
    return true;
  }
}

function inView(task: TaskRecord, view: View): boolean {
  if (view === "all") return true;
  if (view === "active") return activeStates.has(task.status);
  return task.status === view;
}

export default function App() {
  const [tasks, setTasks] = useState<TaskRecord[]>([]);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [queues, setQueues] = useState<Queue[]>([]);
  const [categories, setCategories] = useState<Category[]>([]);
  const [progress, setProgress] = useState<Record<string, TaskProgress>>({});
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [view, setView] = useState<View>("all");
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<TaskSort>("newest");
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const [bulkBusy, setBulkBusy] = useState(false);
  const [addOpen, setAddOpen] = useState(false);
  const [addSeed, setAddSeed] = useState("");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [queuesOpen, setQueuesOpen] = useState(false);
  const [queueFilter, setQueueFilter] = useState("all");
  const [groupByCategory, setGroupByCategory] = useState(initialGroupByCategory);
  const [groupFilter, setGroupFilter] = useState(ALL_GROUP_FILTER);
  const [removeTarget, setRemoveTarget] = useState<TaskRecord | null>(null);
  const [removePartial, setRemovePartial] = useState(false);
  const [removePending, setRemovePending] = useState(false);
  const [toast, setToast] = useState<{ id: number; message: string } | null>(null);
  const [maximized, setMaximized] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);
  const toastId = useRef(0);
  const modalOpenRef = useRef(false);
  const openAddRef = useRef<(seed?: string) => void>(() => undefined);
  const appWindow = useMemo(() => getCurrentWindow(), []);

  const showToast = useCallback((message: string) => {
    toastId.current += 1;
    setToast({ id: toastId.current, message });
  }, []);

  const openAdd = useCallback((seed = "") => {
    setAddSeed(seed);
    setAddOpen(true);
  }, []);

  useEffect(() => {
    modalOpenRef.current = addOpen || settingsOpen || queuesOpen || removeTarget !== null;
    openAddRef.current = openAdd;
  }, [addOpen, settingsOpen, queuesOpen, removeTarget, openAdd]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const sync = () => {
      void appWindow
        .isMaximized()
        .then((value) => {
          if (!disposed) setMaximized(value);
        })
        .catch(() => undefined);
    };
    sync();
    void appWindow
      .onResized(sync)
      .then((stop) => {
        if (disposed) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [appWindow]);

  const load = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const [nextTasks, nextSettings, nextQueues, nextCategories] = await Promise.all([
        api.listTasks(),
        api.getSettings(),
        api.listQueues(),
        api.listCategories(),
      ]);
      setTasks(nextTasks);
      setSettings(nextSettings);
      setQueues(nextQueues);
      setCategories(nextCategories);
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
              const live = previous[task.id];
              if (!live) return previous;
              if (
                task.status === "pausing" ||
                task.status === "paused" ||
                task.status === "failed"
              ) {
                return {
                  ...previous,
                  [task.id]: { ...live, speedBps: 0, activeConnections: 0 },
                };
              }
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
          queuesChanged: (nextQueues) => {
            if (!disposed) setQueues(nextQueues);
          },
          categoriesChanged: (nextCategories) => {
            if (!disposed) setCategories(nextCategories);
          },
          clipboardLinks: (urls) => {
            if (disposed) return;
            if (modalOpenRef.current) {
              showToast("剪贴板中有下载链接；关闭当前窗口后可按 Ctrl+N 粘贴。");
              return;
            }
            openAddRef.current(urls.join("\n"));
            showToast("从剪贴板发现下载链接，已填入新建窗口");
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
      if (key === "n" && !addOpen && !settingsOpen && !queuesOpen && !removeTarget) {
        event.preventDefault();
        openAdd("");
      }
      if (key === "f" && !addOpen && !settingsOpen && !queuesOpen && !removeTarget) {
        event.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", handleKey);
    return () => window.removeEventListener("keydown", handleKey);
  }, [addOpen, settingsOpen, queuesOpen, removeTarget, openAdd]);

  useEffect(() => {
    if (queueFilter !== "all" && !queues.some((queue) => queue.id === queueFilter)) {
      setQueueFilter("all");
    }
  }, [queues, queueFilter]);

  useEffect(() => {
    try {
      window.localStorage.setItem(GROUP_VIEW_STORAGE_KEY, groupByCategory ? "1" : "0");
    } catch {
      // The view preference is optional; a blocked storage must not affect tasks.
    }
  }, [groupByCategory]);

  useEffect(() => {
    if (!groupByCategory || groupFilter === ALL_GROUP_FILTER || groupFilter === UNCATEGORIZED_GROUP) {
      return;
    }
    if (!categories.some((category) => categoryGroupId(category.id) === groupFilter)) {
      setGroupFilter(ALL_GROUP_FILTER);
    }
  }, [categories, groupByCategory, groupFilter]);

  const displayedTasks = useMemo(
    () =>
      tasks.map((task) => {
        const live = progress[task.id];
        if (!live) return task;
        if (task.status !== "downloading") {
          return { ...task, segmentProgress: live.segmentProgress };
        }
        return {
          ...task,
          bytes: live.bytes,
          totalBytes: live.totalBytes ?? task.totalBytes,
          speedBps: live.speedBps,
          activeConnections: live.activeConnections,
          segmentProgress: live.segmentProgress,
        };
      }),
    [tasks, progress],
  );

  const scopedTasks = useMemo(
    () =>
      queueFilter === "all"
        ? displayedTasks
        : displayedTasks.filter((task) => task.queueId === queueFilter),
    [displayedTasks, queueFilter],
  );

  const counts = useMemo(() => {
    const result: Record<View, number> = {
      all: scopedTasks.length,
      active: 0,
      paused: 0,
      completed: 0,
      failed: 0,
    };
    for (const task of scopedTasks) {
      if (task.status === "paused") result.paused += 1;
      else if (task.status === "completed") result.completed += 1;
      else if (task.status === "failed") result.failed += 1;
      else result.active += 1;
    }
    return result;
  }, [scopedTasks]);

  const aggregateSpeed = useMemo(
    () =>
      scopedTasks
        .filter((task) => task.status === "downloading")
        .reduce((sum, task) => sum + task.speedBps, 0),
    [scopedTasks],
  );

  const matchedTasks = useMemo(
    () =>
      scopedTasks.filter(
        (task) => inView(task, view) && taskMatchesSearch(task, query, categories),
      ),
    [scopedTasks, view, query, categories],
  );

  const groupCounts = useMemo(
    () => categoryCounts(matchedTasks, categories),
    [matchedTasks, categories],
  );

  const visibleTasks = useMemo(() => {
    const filtered = matchedTasks.filter(
      (task) =>
        !groupByCategory || taskMatchesGroup(task, groupFilter, categories),
    );
    return [...filtered].sort((left, right) => {
      if (sort === "name") return left.name.localeCompare(right.name, "zh-CN");
      if (sort === "progress") return formatPercent(right) - formatPercent(left);
      if (sort === "queue") {
        const queueOrder = new Map(queues.map((queue) => [queue.id, queue.sortOrder]));
        return (
          (queueOrder.get(left.queueId) ?? 0) - (queueOrder.get(right.queueId) ?? 0) ||
          left.position - right.position ||
          left.createdAt.localeCompare(right.createdAt)
        );
      }
      return new Date(right.createdAt).getTime() - new Date(left.createdAt).getTime();
    });
  }, [matchedTasks, sort, queues, groupByCategory, groupFilter, categories]);

  const visibleGroups = useMemo(
    () => (groupByCategory ? groupTasksByCategory(visibleTasks, categories) : []),
    [groupByCategory, visibleTasks, categories],
  );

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
      if (action === "pause") await api.pauseTask(task.id);
      else if (action === "resume") {
        clearProgress(task.id);
        await api.resumeTask(task.id);
      } else if (action === "open") await api.openTask(task.id);
      else if (action === "reveal") await api.revealTask(task.id);
      else if (action === "up") await api.moveTask(task.id, "up");
      else if (action === "down") await api.moveTask(task.id, "down");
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
      const entireQueue = queueFilter !== "all";
      if (kind === "pause") {
        if (entireQueue) await api.pauseQueue(queueFilter);
        else await api.pauseAll();
      } else if (entireQueue) {
        setProgress({});
        await api.resumeQueue(queueFilter);
      } else {
        setProgress({});
        await api.resumeAll();
      }
      showToast(
        kind === "pause"
          ? entireQueue
            ? "已请求暂停此队列中的活动任务"
            : "已请求暂停活动任务"
          : entireQueue
            ? "已继续此队列中的已暂停任务"
            : "已继续所有已暂停任务",
      );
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
      const deletePartial = removePartial && removeTarget.status !== "completed";
      await api.removeTask(removeTarget.id, deletePartial);
      setTasks((previous) => previous.filter((task) => task.id !== removeTarget.id));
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
      setTasks((previous) => previous.filter((task) => task.status !== "completed"));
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

  const windowError = (failure: unknown) => showToast(messageOf(failure));
  const minimize = () => void appWindow.minimize().catch(windowError);
  const toggleMaximize = () => void appWindow.toggleMaximize().catch(windowError);
  const closeWindow = () => void appWindow.close().catch(windowError);

  const hasRunning = scopedTasks.some(
    (task) => task.status === "downloading" || task.status === "queued",
  );
  const hasPaused = scopedTasks.some((task) => task.status === "paused");
  const filterEmpty = emptyCopy[view];
  const isSearching = query.trim().length > 0;
  const isQueueFiltered = queueFilter !== "all";
  const isCategoryFiltered = groupByCategory && groupFilter !== ALL_GROUP_FILTER;
  const activeGroupName =
    groupCounts.find((group) => group.id === groupFilter)?.name ?? "未分类";
  const hasListFilter = isSearching || isQueueFiltered || view !== "all" || isCategoryFiltered;
  const statusSummary = hasRunning
    ? `${counts.active} 个活动任务${aggregateSpeed > 0 ? ` · 合计 ${formatSpeed(aggregateSpeed)}` : ""}`
    : counts.paused > 0
      ? `${counts.paused} 个任务等待继续`
      : counts.failed > 0
        ? `${counts.failed} 个任务需要处理`
        : "队列已处理完毕";

  const resetListFilters = () => {
    setQuery("");
    setView("all");
    setQueueFilter("all");
    setGroupFilter(ALL_GROUP_FILTER);
  };

  const toggleCategoryGrouping = () => {
    setGroupByCategory((previous) => !previous);
    setGroupFilter(ALL_GROUP_FILTER);
  };

  const renderTaskCard = (task: TaskRecord) => (
    <TaskCard
      key={task.id}
      task={task}
      expanded={expanded.has(task.id)}
      busy={busy.has(task.id)}
      canReorder={manualReorderEnabled(sort, groupByCategory)}
      onToggle={() => toggleExpanded(task.id)}
      onAction={(action) => void act(task, action)}
      onToast={showToast}
    />
  );

  return (
    <div className={`app-window ${maximized ? "is-maximized" : ""}`}>
      <header
        className="titlebar"
        data-tauri-drag-region
        onDoubleClick={(event) => {
          if ((event.target as HTMLElement).closest(".window-controls")) return;
          toggleMaximize();
        }}
      >
        <div className="titlebar-identity" data-tauri-drag-region>
          <span className="app-icon" aria-hidden="true">
            <Icon name="download" size={15} strokeWidth={2.2} />
          </span>
          <span className="titlebar-title">MTD 多线程下载器</span>
          <span className="titlebar-divider" aria-hidden="true" />
          <span className="titlebar-context">下载管理</span>
        </div>
        <div className="window-controls">
          <button
            type="button"
            className="caption-button"
            onClick={minimize}
            aria-label="最小化"
            title="最小化"
          >
            <span className="caption-glyph" aria-hidden="true">
              &#xE921;
            </span>
          </button>
          <button
            type="button"
            className="caption-button"
            onClick={toggleMaximize}
            aria-label={maximized ? "还原" : "最大化"}
            title={maximized ? "还原" : "最大化"}
          >
            <span className="caption-glyph" aria-hidden="true">
              {maximized ? "\uE923" : "\uE922"}
            </span>
          </button>
          <button
            type="button"
            className="caption-button caption-close"
            onClick={closeWindow}
            aria-label="关闭"
            title="关闭"
          >
            <span className="caption-glyph" aria-hidden="true">
              &#xE8BB;
            </span>
          </button>
        </div>
      </header>

      <div className="command-bar">
        <nav className="tabs" aria-label="任务分类">
          {filters.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`tab ${view === item.id ? "active" : ""}`}
              onClick={() => setView(item.id)}
              aria-current={view === item.id ? "page" : undefined}
            >
              <span>{item.label}</span>
              <span className="tab-count">{counts[item.id]}</span>
            </button>
          ))}
        </nav>
        <div className="command-actions">
          <button
            type="button"
            className="button secondary compact"
            onClick={() => setQueuesOpen(true)}
            aria-label="打开队列管理"
          >
            <Icon name="box" size={15} />
            <span>队列</span>
          </button>
          <button
            type="button"
            className="button secondary compact"
            onClick={() => setSettingsOpen(true)}
            aria-label="打开设置"
          >
            <Icon name="settings" size={15} />
            <span>设置</span>
          </button>
          <button
            type="button"
            className="button primary new-download-button"
            onClick={() => openAdd("")}
          >
            <Icon name="plus" size={16} strokeWidth={2.2} />
            新建下载
            <kbd>Ctrl N</kbd>
          </button>
        </div>
      </div>

      {!loading && !loadError && tasks.length > 0 && (
        <section className="list-toolbar" aria-label="任务列表工具栏">
          <div className="list-heading">
            <h1>{viewTitles[view]}</h1>
            <span className="count-badge">{counts[view]}</span>
            <span className="list-summary">{statusSummary}</span>
          </div>
          <div className="list-tools">
            {hasRunning && (
              <button
                type="button"
                className="button ghost compact"
                onClick={() => void bulkAction("pause")}
                disabled={bulkBusy}
              >
                <Icon name="pause" size={14} />
                {queueFilter === "all" ? "全部暂停" : "暂停此队列"}
              </button>
            )}
            {hasPaused && (
              <button
                type="button"
                className="button ghost compact"
                onClick={() => void bulkAction("resume")}
                disabled={bulkBusy}
              >
                <Icon name="play" size={14} />
                {queueFilter === "all" ? "全部继续" : "继续此队列"}
              </button>
            )}
            {view === "completed" && counts.completed > 0 && (
              <button
                type="button"
                className="button ghost compact"
                onClick={() => void clearCompleted()}
                disabled={bulkBusy}
              >
                <Icon name="trash" size={14} />
                清除记录
              </button>
            )}
            <button
              type="button"
              className={`button compact group-view-toggle ${groupByCategory ? "active" : "ghost"}`}
              aria-pressed={groupByCategory}
              aria-label="按分类分组查看任务"
              title={groupByCategory ? "切换到平铺任务列表" : "按下载分类分组查看任务"}
              onClick={toggleCategoryGrouping}
            >
              <Icon name="all" size={14} />
              分类分组
            </button>
            <label className="sort-box queue-filter-box">
              <span className="sr-only">筛选队列</span>
              <select
                aria-label="筛选队列"
                value={queueFilter}
                onChange={(event) => setQueueFilter(event.target.value)}
              >
                <option value="all">全部队列</option>
                {queues.map((queue) => (
                  <option key={queue.id} value={queue.id}>
                    {queue.name}
                    {queue.paused ? "（暂停）" : ""}
                  </option>
                ))}
              </select>
              <Icon name="chevron" size={13} />
            </label>
            <label className="search-box">
              <span className="sr-only">搜索任务</span>
              <Icon name="search" size={15} />
              <input
                ref={searchRef}
                type="search"
                value={query}
                placeholder="搜索文件名、链接或分类"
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
                  <Icon name="close" size={13} />
                </button>
              )}
            </label>
            <label className="sort-box">
              <span className="sr-only">排序方式</span>
              <select
                value={sort}
                onChange={(event) => setSort(event.target.value as typeof sort)}
              >
                <option value="newest">最新加入</option>
                <option value="queue">
                  {groupByCategory ? "队列顺序" : "队列顺序（可手动调整）"}
                </option>
                <option value="name">按名称</option>
                <option value="progress">按进度</option>
              </select>
              <Icon name="chevron" size={13} />
            </label>
          </div>
        </section>
      )}

      <main className="workspace">
        {!loading && !loadError && tasks.length > 0 && groupByCategory && (
          <div className="category-strip" role="group" aria-label="按分类筛选任务">
            <span className="category-strip-label">
              <Icon name="box" size={13} />
              分类
            </span>
            <div className="category-chips">
              {groupCounts
                .filter(
                  (group) =>
                    group.id !== UNCATEGORIZED_GROUP ||
                    group.count > 0 ||
                    groupFilter === UNCATEGORIZED_GROUP,
                )
                .map((group) => (
                  <button
                    key={group.id}
                    type="button"
                    className={`category-chip ${groupFilter === group.id ? "active" : ""}`}
                    aria-pressed={groupFilter === group.id}
                    onClick={() => setGroupFilter(group.id)}
                  >
                    <span>{group.name}</span>
                    <span className="category-chip-count">{group.count}</span>
                  </button>
                ))}
            </div>
          </div>
        )}
        {loading ? (
          <div className="loading-layout" aria-label="正在载入任务">
            <div className="skeleton skeleton-title" />
            <div className="skeleton skeleton-card" />
            <div className="skeleton skeleton-card" />
            <div className="skeleton skeleton-card" />
          </div>
        ) : loadError ? (
          <div className="state-panel error-panel" role="alert">
            <div className="state-icon danger">
              <Icon name="warning" size={26} />
            </div>
            <h2>应用没有成功载入</h2>
            <p>{loadError}</p>
            <button type="button" className="button primary" onClick={() => void load()}>
              <Icon name="refresh" size={15} />
              再试一次
            </button>
          </div>
        ) : tasks.length === 0 ? (
          <section className="state-panel empty-state">
            <div className="state-icon">
              <Icon name={filterEmpty.icon} size={30} />
            </div>
            <h2>{filterEmpty.title}</h2>
            <p>{filterEmpty.body}</p>
            <div className="empty-actions">
              <button
                type="button"
                className="button primary"
                onClick={() => openAdd("")}
              >
                <Icon name="plus" size={15} strokeWidth={2.2} />
                新建下载
              </button>
              <button
                type="button"
                className="button secondary"
                onClick={() => {
                  if (settings)
                    void api
                      .openDirectory(settings.downloadDir)
                      .catch((failure) => showToast(messageOf(failure)));
                }}
              >
                <Icon name="folder" size={15} />
                打开下载文件夹
              </button>
            </div>
            <div className="empty-hint">
              <span>
                <kbd>Ctrl N</kbd> 新建下载
              </span>
              <span>
                <kbd>Ctrl F</kbd> 搜索任务
              </span>
              <span>文件只保存在本机</span>
            </div>
          </section>
        ) : visibleTasks.length === 0 ? (
          <section className="state-panel compact-state">
            <div className="state-icon">
              <Icon name={isSearching ? "search" : isCategoryFiltered ? "box" : filterEmpty.icon} size={24} />
            </div>
            <h2>
              {isSearching
                ? `没有找到“${query.trim()}”`
                : isCategoryFiltered
                  ? `“${activeGroupName}”分类下没有符合条件的任务`
                  : isQueueFiltered
                    ? "这个队列里还没有符合条件的任务"
                    : filterEmpty.title}
            </h2>
            <p>
              {isSearching
                ? "搜索会匹配文件名、链接和分类名，不区分大小写；可以清除筛选查看全部任务。"
                : isCategoryFiltered
                  ? "切换分类可以查看其他任务；也可以清除筛选回到全部任务。"
                  : isQueueFiltered
                    ? "切换队列可以查看其他任务；队列到点后会按照计划自动开始。"
                    : filterEmpty.body}
            </p>
            {hasListFilter && (
              <button
                type="button"
                className="button secondary"
                onClick={resetListFilters}
              >
                清除全部筛选
              </button>
            )}
          </section>
        ) : (
          <section className="task-table" aria-label="下载任务列表">
            <div className="task-list-head" aria-hidden="true">
              <span>任务</span>
              <span>进度 / 速度</span>
              <span className="task-list-head-actions">操作</span>
            </div>
            <div className="task-list">
              {groupByCategory
                ? visibleGroups.map((group) => (
                    <section
                      key={group.id}
                      className="task-group"
                      aria-label={`${group.name}分类`}
                    >
                      <header className="task-group-head">
                        <h2>{group.name}</h2>
                        <span className="count-badge">{group.tasks.length}</span>
                        <span className="task-group-rule" aria-hidden="true" />
                      </header>
                      <div className="task-group-list">
                        {group.tasks.map((task) => renderTaskCard(task))}
                      </div>
                    </section>
                  ))
                : visibleTasks.map((task) => renderTaskCard(task))}
            </div>
          </section>
        )}
      </main>

      <footer className="statusbar" aria-label="应用状态">
        <div className="statusbar-left">
          <span>{displayedTasks.length} 个任务</span>
          <span className="statusbar-sep" aria-hidden="true" />
          <span className={`run-indicator ${hasRunning ? "live" : ""}`}>
            <i aria-hidden="true" />
            {hasRunning ? `${counts.active} 个进行中` : "空闲"}
          </span>
          {hasRunning && aggregateSpeed > 0 && <span>{formatSpeed(aggregateSpeed)}</span>}
        </div>
        <div className="statusbar-right">
          <span>
            {settings && settings.globalRateLimit > 0
              ? `全局限速 ${formatBytes(settings.globalRateLimit)}/s`
              : "全局限速 不限"}
          </span>
          <button
            type="button"
            className="status-button"
            onClick={() => {
              if (settings)
                void api
                  .openDirectory(settings.downloadDir)
                  .catch((failure) => showToast(messageOf(failure)));
            }}
          >
            打开下载文件夹
          </button>
          <span className="statusbar-sep" aria-hidden="true" />
            <span className="version-label">v2.2.0</span>
        </div>
      </footer>

      {addOpen && settings && (
        <AddDialog
          settings={settings}
          queues={queues}
          defaultQueueId={isQueueFiltered ? queueFilter : "default"}
          initialUrls={addSeed}
          onClose={() => {
            setAddOpen(false);
            setAddSeed("");
          }}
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
          categories={categories}
          onCategoriesChanged={setCategories}
          onClose={() => setSettingsOpen(false)}
          onSaved={setSettings}
          onToast={showToast}
        />
      )}

      {queuesOpen && (
        <QueueDialog
          queues={queues}
          onQueuesChanged={setQueues}
          onClose={() => setQueuesOpen(false)}
          onToast={showToast}
        />
      )}

      {removeTarget && (
        <Modal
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
              <div className="modal-foot-note">本地文件不会被自动删除</div>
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
          <Icon name="check" size={15} />
          {toast.message}
        </div>
      )}
    </div>
  );
}
