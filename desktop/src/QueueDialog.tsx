import { useEffect, useState } from "react";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { api, messageOf } from "./api";
import { Icon } from "./icons";
import { Modal } from "./Modal";
import type { CompletionAction, Queue } from "./types";

const weekdays: { day: number; label: string }[] = [
  { day: 1, label: "一" },
  { day: 2, label: "二" },
  { day: 3, label: "三" },
  { day: 4, label: "四" },
  { day: 5, label: "五" },
  { day: 6, label: "六" },
  { day: 7, label: "日" },
];

function timeText(minute: number): string {
  return `${String(Math.floor(minute / 60)).padStart(2, "0")}:${String(minute % 60).padStart(2, "0")}`;
}

function parseTime(value: string): number | null {
  const match = /^(\d{1,2}):(\d{2})$/.exec(value.trim());
  if (!match) return null;
  const hour = Number(match[1]);
  const minute = Number(match[2]);
  if (minute > 59 || hour > 24 || (hour === 24 && minute !== 0)) return null;
  return hour * 60 + minute;
}

function scheduleSummary(queue: Queue): string {
  if (!queue.scheduleEnabled) return "全天可下载";
  const days = queue.scheduleDays;
  const dayText = days.length === 7 ? "每天" : days.map((day) => `周${weekdays[day - 1]?.label ?? day}`).join("、");
  return `${dayText} ${timeText(queue.scheduleStartMinute)}–${timeText(queue.scheduleEndMinute)}`;
}

function emptyQueue(sortOrder: number): Queue {
  return {
    id: "",
    name: "新队列",
    sortOrder,
    concurrency: 2,
    paused: false,
    scheduleEnabled: false,
    scheduleStartMinute: 9 * 60,
    scheduleEndMinute: 18 * 60,
    scheduleDays: [1, 2, 3, 4, 5],
    completionAction: "none",
    directory: null,
  };
}

export function QueueDialog({
  queues,
  onClose,
  onQueuesChanged,
  onToast,
}: {
  queues: Queue[];
  onClose: () => void;
  onQueuesChanged: (queues: Queue[]) => void;
  onToast: (message: string) => void;
}) {
  const initial = queues.find((queue) => queue.id === "default") ?? queues[0] ?? null;
  const [selectedId, setSelectedId] = useState(initial?.id ?? "");
  const [draft, setDraft] = useState<Queue>(initial ?? emptyQueue(queues.length));
  const [startText, setStartText] = useState(initial ? timeText(initial.scheduleStartMinute) : "09:00");
  const [endText, setEndText] = useState(initial ? timeText(initial.scheduleEndMinute) : "18:00");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = async (preferredId?: string) => {
    const next = await api.listQueues();
    onQueuesChanged(next);
    const target = next.find((queue) => queue.id === (preferredId ?? selectedId)) ?? next[0];
    if (target) select(target);
  };

  const select = (queue: Queue) => {
    setSelectedId(queue.id);
    setDraft({ ...queue, scheduleDays: [...queue.scheduleDays] });
    setStartText(timeText(queue.scheduleStartMinute));
    setEndText(timeText(queue.scheduleEndMinute));
    setError(null);
  };

  useEffect(() => {
    if (!selectedId && initial) select(initial);
    // Only synchronize selection when the selected queue disappears.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedId, queues]);

  const pickDirectory = async () => {
    const picked = await open({
      directory: true,
      multiple: false,
      defaultPath: draft.directory ?? undefined,
      title: "选择此队列的默认保存文件夹",
    });
    if (typeof picked === "string") setDraft((previous) => ({ ...previous, directory: picked }));
  };

  const run = async (operation: () => Promise<void>, success?: string) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await operation();
      if (success) onToast(success);
    } catch (failure) {
      setError(messageOf(failure));
    } finally {
      setBusy(false);
    }
  };

  const save = () =>
    run(async () => {
      const start = parseTime(startText);
      const end = parseTime(endText);
      if (start === null || start >= 1440 || end === null || end > 1440) {
        throw new Error("时间格式应为 HH:MM；结束时间可写 24:00，且必须晚于开始时间。");
      }
      if (!draft.name.trim()) throw new Error("队列名称不能为空。");
      if (draft.scheduleEnabled && draft.scheduleDays.length === 0) {
        throw new Error("启用计划时至少选择一天。");
      }
      const saved = await api.saveQueue({
        ...draft,
        name: draft.name.trim(),
        directory: draft.directory?.trim() || null,
        scheduleStartMinute: start,
        scheduleEndMinute: end,
      });
      await refresh(saved.id);
      onToast("队列设置已保存");
    });

  const add = () =>
    run(async () => {
      const saved = await api.saveQueue(emptyQueue(queues.length));
      await refresh(saved.id);
      onToast("已新建队列");
    });

  const remove = (queue: Queue) =>
    run(async () => {
      const accepted = await confirm(
        `删除队列「${queue.name}」？队列中的任务会移到默认队列，已下载的文件不受影响。`,
        { title: "删除队列", kind: "warning" },
      );
      if (!accepted) return;
      await api.deleteQueue(queue.id);
      await refresh();
      onToast("队列已删除");
    });

  const togglePaused = (queue: Queue) =>
    run(async () => {
      if (queue.paused) await api.resumeQueue(queue.id);
      else await api.pauseQueue(queue.id);
      await refresh(queue.id);
      onToast(queue.paused ? "队列已恢复" : "队列已暂停");
    });

  const move = (queue: Queue, direction: "up" | "down") =>
    run(async () => {
      await api.moveQueue(queue.id, direction);
      await refresh(queue.id);
    });

  return (
    <Modal
      title="队列"
      description="为不同任务设置独立的并发、下载时段和完成动作；计划到点后自动开始，窗口无需一直打开。"
      onClose={() => {
        if (!busy) onClose();
      }}
      size="wide"
      footer={
        <>
          <div className="modal-foot-note">
            <Icon name="clock" size={15} />
            每日计划窗口在该队列暂停时不会启动任务
          </div>
          <button type="button" className="button secondary" onClick={() => void add()} disabled={busy}>
            <Icon name="plus" size={15} />
            新建队列
          </button>
          <button type="button" className="button primary" onClick={() => void save()} disabled={busy}>
            {busy ? "正在保存…" : "保存队列设置"}
          </button>
        </>
      }
    >
      <div className="queue-manager">
        <div className="queue-list" aria-label="队列列表">
          {queues.map((queue, index) => (
            <div
              key={queue.id}
              className={`queue-list-item ${queue.id === selectedId ? "active" : ""}`}
            >
              <button type="button" className="queue-select-button" onClick={() => select(queue)}>
                <span className="queue-list-name">
                  {queue.name}
                  {queue.id === "default" && <em>默认</em>}
                  {queue.paused && <em className="paused">已暂停</em>}
                </span>
                <span className="queue-list-summary">
                  {queue.concurrency} 路并发 · {scheduleSummary(queue)}
                </span>
              </button>
              <div className="queue-row-actions">
                <button
                  type="button"
                  className="mini-action"
                  title="上移"
                  aria-label={`上移队列 ${queue.name}`}
                  disabled={busy || index === 0}
                  onClick={() => void move(queue, "up")}
                >
                  ↑
                </button>
                <button
                  type="button"
                  className="mini-action"
                  title="下移"
                  aria-label={`下移队列 ${queue.name}`}
                  disabled={busy || index === queues.length - 1}
                  onClick={() => void move(queue, "down")}
                >
                  ↓
                </button>
                <button
                  type="button"
                  className="mini-action"
                  title={queue.paused ? "恢复队列" : "暂停队列"}
                  aria-label={queue.paused ? `恢复队列 ${queue.name}` : `暂停队列 ${queue.name}`}
                  disabled={busy}
                  onClick={() => void togglePaused(queue)}
                >
                  <Icon name={queue.paused ? "play" : "pause"} size={13} />
                </button>
                {queue.id !== "default" && (
                  <button
                    type="button"
                    className="mini-action danger"
                    title="删除队列"
                    aria-label={`删除队列 ${queue.name}`}
                    disabled={busy}
                    onClick={() => void remove(queue)}
                  >
                    <Icon name="trash" size={13} />
                  </button>
                )}
              </div>
            </div>
          ))}
        </div>

        <div className="queue-edit-form">
          <div className="form-grid two">
            <div className="field-group compact-group">
              <label className="field-label" htmlFor="queue-name">
                队列名称
              </label>
              <input
                id="queue-name"
                className="input"
                maxLength={40}
                value={draft.name}
                onChange={(event) => setDraft({ ...draft, name: event.target.value })}
              />
            </div>
            <div className="field-group compact-group">
              <label className="field-label" htmlFor="queue-concurrency">
                同时下载任务数 <span>1–16</span>
              </label>
              <input
                id="queue-concurrency"
                className="input"
                type="number"
                min={1}
                max={16}
                value={draft.concurrency}
                onChange={(event) =>
                  setDraft({
                    ...draft,
                    concurrency: Math.max(1, Math.min(16, Number(event.target.value) || 1)),
                  })
                }
              />
            </div>
          </div>

          <div className="field-group compact-group">
            <label className="field-label" htmlFor="queue-directory">
              此队列的默认保存位置 <span>留空则使用全局默认位置</span>
            </label>
            <div className="input-with-button">
              <input
                id="queue-directory"
                className="input"
                value={draft.directory ?? ""}
                placeholder="跟随设置中的默认保存位置"
                onChange={(event) => setDraft({ ...draft, directory: event.target.value })}
                spellCheck={false}
              />
              <button type="button" className="button secondary compact" onClick={() => void pickDirectory()}>
                选择文件夹
              </button>
              {draft.directory && (
                <button
                  type="button"
                  className="button ghost compact"
                  onClick={() => setDraft({ ...draft, directory: null })}
                >
                  使用默认
                </button>
              )}
            </div>
          </div>

          <label className="switch-row inline-switch">
            <input
              type="checkbox"
              checked={draft.scheduleEnabled}
              onChange={(event) => setDraft({ ...draft, scheduleEnabled: event.target.checked })}
            />
            <span className="switch-track" aria-hidden="true">
              <span className="switch-thumb" />
            </span>
            <span>
              <strong>按时间段运行</strong>
              <small>时间窗之外只排队不开始；跨午夜时段算在开始当天</small>
            </span>
          </label>

          {draft.scheduleEnabled && (
            <div className="queue-schedule">
              <div className="form-grid two">
                <div className="field-group compact-group">
                  <label className="field-label" htmlFor="queue-start">
                    开始时间
                  </label>
                  <input
                    id="queue-start"
                    className="input"
                    value={startText}
                    placeholder="09:00"
                    onChange={(event) => setStartText(event.target.value)}
                  />
                </div>
                <div className="field-group compact-group">
                  <label className="field-label" htmlFor="queue-end">
                    结束时间
                  </label>
                  <input
                    id="queue-end"
                    className="input"
                    value={endText}
                    placeholder="24:00"
                    onChange={(event) => setEndText(event.target.value)}
                  />
                </div>
              </div>
              <div className="weekday-row" aria-label="运行星期">
                {weekdays.map((weekday) => (
                  <label key={weekday.day} className="weekday-chip">
                    <input
                      type="checkbox"
                      checked={draft.scheduleDays.includes(weekday.day)}
                      onChange={(event) => {
                        const days = event.target.checked
                          ? [...draft.scheduleDays, weekday.day]
                          : draft.scheduleDays.filter((day) => day !== weekday.day);
                        setDraft({ ...draft, scheduleDays: days.sort((a, b) => a - b) });
                      }}
                    />
                    <span>{weekday.label}</span>
                  </label>
                ))}
              </div>
            </div>
          )}

          <div className="field-group compact-group">
            <label className="field-label" htmlFor="queue-completion">
              此队列中的任务全部完成后
            </label>
            <select
              id="queue-completion"
              className="input select"
              value={draft.completionAction}
              onChange={(event) =>
                setDraft({ ...draft, completionAction: event.target.value as CompletionAction })
              }
            >
              <option value="none">不执行操作</option>
              <option value="open_file">打开刚下载的文件</option>
              <option value="open_folder">打开所在文件夹</option>
            </select>
          </div>
        </div>
      </div>
      {error && (
        <p className="notice error" role="alert">
          <Icon name="warning" size={16} />
          {error}
        </p>
      )}
    </Modal>
  );
}
