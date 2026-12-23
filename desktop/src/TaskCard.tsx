import { useState } from "react";
import {
  fileKind,
  formatBytes,
  formatEta,
  formatPercent,
  formatSpeed,
  formatTime,
  hostOf,
  statusLabel,
} from "./format";
import { Icon } from "./icons";
import { buildProgressSlices, taskTimestamp } from "./taskView";
import type { TaskRecord } from "./types";

export type TaskAction = "pause" | "resume" | "remove" | "open" | "reveal" | "up" | "down";

const activeStatuses = new Set(["queued", "downloading", "pausing", "verifying", "finalizing"]);

export function TaskCard({
  task,
  expanded,
  busy,
  canReorder = false,
  onToggle,
  onAction,
  onToast,
}: {
  task: TaskRecord;
  expanded: boolean;
  busy: boolean;
  canReorder?: boolean;
  onToggle: () => void;
  onAction: (action: TaskAction) => void;
  onToast: (message: string) => void;
}) {
  const [copied, setCopied] = useState<"link" | "path" | null>(null);
  const kind = fileKind(task.name);
  const percent = formatPercent(task);
  const eta = formatEta(task);
  const time = taskTimestamp(task);
  const slices = buildProgressSlices(task.segmentProgress, task.totalBytes);
  const hasSegmentBars = slices.length > 1;
  const isActive = activeStatuses.has(task.status);
  const isRunning = task.status === "downloading";
  const isRetryWaiting = task.status === "queued" && Boolean(task.retryAt);
  const knownTotal = !!task.totalBytes && task.totalBytes > 0;
  const tone =
    task.status === "completed"
      ? "done"
      : task.status === "failed"
        ? "fail"
        : task.status === "paused"
          ? "paused"
          : "active";

  const copy = async (text: string, which: "link" | "path") => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(which);
      window.setTimeout(() => setCopied(null), 1500);
    } catch {
      onToast("复制失败，请手动选择文本复制");
    }
  };

  const primaryLabel =
    task.status === "failed" ? "重试" : task.status === "paused" ? "继续下载" : "暂停任务";
  const primaryIcon =
    task.status === "failed" ? "refresh" : task.status === "paused" ? "play" : "pause";
  const primaryAction: TaskAction =
    task.status === "failed" ? "resume" : task.status === "paused" ? "resume" : "pause";
  const canPrimary = task.status !== "pausing" && (task.status !== "completed" || isActive);
  const isReorderable =
    task.status === "queued" || task.status === "paused" || task.status === "failed";

  return (
    <article
      className={`task-card tone-${tone} ${expanded ? "expanded" : ""}`}
      aria-labelledby={`task-name-${task.id}`}
    >
      <div className="task-row">
        <button
          type="button"
          className="task-main"
          aria-expanded={expanded}
          onClick={onToggle}
        >
          <span className={`kind-badge kind-${kind.tone}`} aria-hidden="true">
            <Icon name="box" size={21} />
            <span>{kind.label}</span>
          </span>
          <span className="task-copy">
            <span className="task-title-line">
              <span className="task-name" id={`task-name-${task.id}`}>
                {task.name}
              </span>
              <span className={`status-pill status-${task.status}`}>
                <span className="status-dot" aria-hidden="true" />
                {isRetryWaiting ? "等待重试" : (statusLabel[task.status] ?? task.status)}
              </span>
            </span>
            <span className="task-meta-line">
              <span>{hostOf(task.url)}</span>
              <span className="meta-separator" aria-hidden="true">
                /
              </span>
              <span className="task-meta-text">
                {task.status === "failed" && task.error ? (
                  <span className="task-error-inline">{task.error.message}</span>
                ) : (
                  <>
                    {task.status === "completed"
                      ? `保存于 ${task.path ?? task.directory}`
                      : isRunning && eta
                        ? `${eta} · ${task.activeConnections}/${task.connections} 连接`
                        : task.status === "queued"
                          ? isRetryWaiting
                            ? `等待自动重试（第 ${task.attempts} 次）`
                            : "等待可用的下载位"
                          : task.status === "paused"
                            ? "进度已保存，可随时继续"
                            : task.status === "verifying" || task.status === "finalizing"
                              ? "正在校验并写入正式文件"
                              : task.status === "pausing"
                                ? "正在安全保存当前进度"
                                : "等待重试"}
                  </>
                )}
              </span>
              {time && (
                <span
                  className="task-timestamp"
                  title={`${time.label} ${new Date(time.iso).toLocaleString("zh-CN")}`}
                >
                  <Icon name="clock" size={11} />
                  <span>
                    {time.label} {formatTime(time.iso)}
                  </span>
                </span>
              )}
            </span>
            <span
              className={`progress-track ${hasSegmentBars ? "segmented" : ""} ${slices.length > 48 ? "dense" : ""} ${isRunning && !knownTotal ? "indeterminate" : ""}`}
              role="progressbar"
              aria-label={
                hasSegmentBars
                  ? `${task.name} 下载进度（${slices.length} 个分段）`
                  : `${task.name} 下载进度`
              }
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={knownTotal || task.status === "completed" ? Math.round(percent) : undefined}
            >
              {hasSegmentBars ? (
                slices.map((slice, index) => {
                  const length = slice.end - slice.start;
                  return (
                    <span
                      key={slice.key}
                      className="progress-segment"
                      style={{ flexGrow: slice.widthPct }}
                      title={`第 ${index + 1} 段：${Math.round(slice.fillPct)}% · ${formatBytes(slice.done)} / ${formatBytes(length)}`}
                    >
                      <span
                        className="progress-segment-fill"
                        style={{ width: `${slice.fillPct}%` }}
                      />
                    </span>
                  );
                })
              ) : (
                <span
                  className="progress-fill"
                  style={{ width: knownTotal || task.status === "completed" ? `${percent}%` : "30%" }}
                />
              )}
            </span>
          </span>
          <span className="task-chevron" aria-hidden="true">
            <Icon name="chevron" size={17} />
          </span>
        </button>

        <div className="task-metrics" aria-label="任务数据">
          <span className="metric-value">
            {knownTotal || task.status === "completed" ? `${percent.toFixed(percent < 10 && percent > 0 ? 1 : 0)}%` : formatBytes(task.bytes)}
          </span>
          <span className="metric-sub">
            {isRunning
              ? formatSpeed(task.speedBps)
              : knownTotal
                ? `${formatBytes(task.bytes)} / ${formatBytes(task.totalBytes)}`
                : task.status === "completed"
                  ? formatBytes(task.bytes)
                  : "等待中"}
          </span>
        </div>

        <div className="task-actions">
          {isActive && (
            <button
              type="button"
              className="row-action primary-action"
              onClick={() => onAction(primaryAction)}
              disabled={busy || !canPrimary}
              aria-label={primaryLabel}
              title={primaryLabel}
            >
              <Icon name={primaryIcon} size={16} />
            </button>
          )}
          {(task.status === "paused" || task.status === "failed") && (
            <button
              type="button"
              className="row-action primary-action"
              onClick={() => onAction("resume")}
              disabled={busy}
              aria-label={primaryLabel}
              title={primaryLabel}
            >
              <Icon name={primaryIcon} size={16} />
            </button>
          )}
          {task.status === "completed" && (
            <button
              type="button"
              className="row-action primary-action"
              onClick={() => onAction("open")}
              disabled={busy}
              aria-label="打开文件"
              title="打开文件"
            >
              <Icon name="open" size={16} />
            </button>
          )}
          {canReorder && isReorderable && (
            <>
              <button
                type="button"
                className="row-action"
                onClick={() => onAction("up")}
                disabled={busy}
                aria-label="上移任务"
                title="在队列中上移"
              >
                <Icon name="chevron" size={16} style={{ transform: "rotate(180deg)" }} />
              </button>
              <button
                type="button"
                className="row-action"
                onClick={() => onAction("down")}
                disabled={busy}
                aria-label="下移任务"
                title="在队列中下移"
              >
                <Icon name="chevron" size={16} />
              </button>
            </>
          )}
          <button
            type="button"
            className="row-action"
            onClick={() => onAction("reveal")}
            disabled={busy}
            aria-label="打开所在文件夹"
            title="打开所在文件夹"
          >
            <Icon name="folder" size={16} />
          </button>
          <button
            type="button"
            className="row-action danger"
            onClick={() => onAction("remove")}
            disabled={busy}
            aria-label="移除任务"
            title="移除任务"
          >
            <Icon name="trash" size={16} />
          </button>
        </div>
      </div>

      {expanded && (
        <div className="task-detail">
          <div className="detail-grid">
            <div className="detail-item span-two">
              <span className="detail-label">来源链接</span>
              <div className="detail-value with-copy">
                <code title={task.url}>{task.url}</code>
                <button
                  type="button"
                  className="copy-button"
                  onClick={() => void copy(task.url, "link")}
                >
                  <Icon name={copied === "link" ? "check" : "copy"} size={14} />
                  {copied === "link" ? "已复制" : "复制"}
                </button>
              </div>
            </div>
            <div className="detail-item">
              <span className="detail-label">连接与调度</span>
              <span className="detail-value">
                {task.connections} 连接 · {task.adaptive ? "自适应分段" : "固定分段"}
                {task.resumedFromBytes ? ` · 已续传 ${formatBytes(task.resumedFromBytes)}` : ""}
              </span>
            </div>
            <div className="detail-item">
              <span className="detail-label">创建时间</span>
              <span className="detail-value">{formatTime(task.createdAt)}</span>
            </div>
            <div className="detail-item span-two">
              <span className="detail-label">保存位置</span>
              <div className="detail-value with-copy">
                <code title={task.path ?? task.directory}>{task.path ?? task.directory}</code>
                {(task.path ?? task.directory) && (
                  <button
                    type="button"
                    className="copy-button"
                    onClick={() => void copy(task.path ?? task.directory, "path")}
                  >
                    <Icon name={copied === "path" ? "check" : "copy"} size={14} />
                    {copied === "path" ? "已复制" : "复制"}
                  </button>
                )}
              </div>
            </div>
            {task.sha256 && (
              <div className="detail-item span-two">
                <span className="detail-label">SHA-256 校验值</span>
                <code className="detail-value hash">{task.sha256}</code>
              </div>
            )}
            {(task.status === "failed" || isRetryWaiting) && task.error && (
              <div className="detail-error span-two" role="alert">
                <Icon name="warning" size={18} />
                <div>
                  <strong>
                    {task.error.message}
                    <span className="error-code">{task.error.code}</span>
                  </strong>
                  {task.error.hint && <p>{task.error.hint}</p>}
                </div>
              </div>
            )}
          </div>
          <div className="detail-footer">
            <span>
              重名处理：
              {task.conflict === "rename"
                ? "自动重命名"
                : task.conflict === "skip"
                  ? "跳过"
                  : task.conflict === "overwrite"
                    ? "覆盖"
                    : "报错"}
              {task.limitRate > 0 ? ` · 任务限速 ${formatBytes(task.limitRate)}/s` : " · 跟随全局限速"}
            </span>
            <span>{task.hasHeaders ? "已使用自定义请求头（安全存储）" : "未使用自定义请求头"}</span>
          </div>
        </div>
      )}
    </article>
  );
}
