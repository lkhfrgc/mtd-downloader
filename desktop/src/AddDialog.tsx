import { useMemo, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, messageOf } from "./api";
import { formatBytes } from "./format";
import { Icon } from "./icons";
import { Modal } from "./Modal";
import type { ConflictPolicy, ProbeView, Queue, Settings, TaskRecord } from "./types";

interface Props {
  settings: Settings;
  queues: Queue[];
  defaultQueueId?: string;
  initialUrls?: string;
  onClose: () => void;
  onAdded: (tasks: TaskRecord[]) => void;
  onToast: (message: string) => void;
}

function validHttpUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return (url.protocol === "http:" || url.protocol === "https:") && !!url.hostname;
  } catch {
    return false;
  }
}

export function AddDialog({
  settings,
  queues,
  defaultQueueId,
  initialUrls = "",
  onClose,
  onAdded,
  onToast,
}: Props) {
  const [urlsText, setUrlsText] = useState(initialUrls);
  const [directory, setDirectory] = useState(settings.downloadDir);
  const [queueId, setQueueId] = useState(
    queues.find((queue) => queue.id === defaultQueueId)?.id ??
      queues.find((queue) => queue.id === "default")?.id ??
      queues[0]?.id ??
      "",
  );
  const [autoCategory, setAutoCategory] = useState(settings.autoSort);
  const [advanced, setAdvanced] = useState(false);
  const [connections, setConnections] = useState(settings.defaultConnections);
  const [adaptive, setAdaptive] = useState(settings.adaptive);
  const [limitKb, setLimitKb] = useState("");
  const [headers, setHeaders] = useState("");
  const [sha256, setSha256] = useState("");
  const [conflict, setConflict] = useState<ConflictPolicy>(settings.defaultConflict);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [probe, setProbe] = useState<ProbeView | null>(null);
  const [probing, setProbing] = useState(false);
  const [probeError, setProbeError] = useState<string | null>(null);

  const urls = useMemo(
    () => urlsText.split(/\r?\n/).map((line) => line.trim()).filter(Boolean),
    [urlsText],
  );
  const invalidUrls = urls.filter((url) => !validHttpUrl(url));
  const single = urls.length === 1;

  const pickDirectory = async () => {
    const picked = await open({
      directory: true,
      multiple: false,
      defaultPath: directory || settings.downloadDir,
      title: "选择保存文件夹",
    });
    if (typeof picked === "string") setDirectory(picked);
  };

  const runProbe = async () => {
    if (!single || invalidUrls.length > 0) return;
    setProbing(true);
    setProbe(null);
    setProbeError(null);
    try {
      setProbe(await api.probeUrl(urls[0]));
    } catch (probeFailure) {
      setProbeError(messageOf(probeFailure));
    } finally {
      setProbing(false);
    }
  };

  const submit = async () => {
    if (submitting || urls.length === 0 || invalidUrls.length > 0 || !directory.trim()) return;
    const expectedSha = sha256.trim().toLowerCase();
    if (expectedSha && (!single || !/^[a-f0-9]{64}$/.test(expectedSha))) {
      setError(single ? "SHA-256 必须是 64 位十六进制字符。" : "SHA-256 校验值只能用于单个链接。");
      return;
    }
    const numericLimit = Number(limitKb || "0");
    if (!Number.isFinite(numericLimit) || numericLimit < 0 || numericLimit > 10_485_760) {
      setError("任务限速必须是 0 到 10485760 KB/s 之间的数字。");
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const added = await api.addTasks({
        urls,
        directory: directory.trim(),
        connections,
        adaptive,
        limitRate: Math.round(numericLimit * 1024),
        conflict,
        headers: headers.trim() ? headers : null,
        sha256: expectedSha || null,
        queueId: queueId || null,
        autoCategory,
      });
      onAdded(added);
      onToast(added.length === 1 ? "任务已加入队列" : `${added.length} 个任务已加入队列`);
      onClose();
    } catch (failure) {
      setError(messageOf(failure));
    } finally {
      setSubmitting(false);
    }
  };

  const footer = (
    <>
      <div className="modal-foot-note">
        <Icon name="shield" size={15} />
        下载先写入 <code>.part</code> 文件，校验完成后才改为正式文件名
      </div>
      <button type="button" className="button secondary" onClick={onClose}>
        取消
      </button>
      <button
        type="button"
        className="button primary"
        disabled={submitting || urls.length === 0 || invalidUrls.length > 0 || !directory.trim()}
        onClick={() => void submit()}
      >
        {submitting ? "正在加入…" : urls.length > 1 ? `加入 ${urls.length} 个任务` : "加入队列"}
        <Icon name="arrow" size={17} />
      </button>
    </>
  );

  return (
    <Modal
      title="新建下载"
      description="粘贴一个或多个直接链接，剩下的交给队列。"
      onClose={onClose}
      footer={footer}
      size="wide"
    >
      <div className="field-group">
        <div className="field-label-row">
          <label htmlFor="download-urls" className="field-label">
            下载链接
          </label>
          <span className="field-hint">每行一个，支持 HTTP / HTTPS</span>
        </div>
        <textarea
          id="download-urls"
          className={`textarea url-textarea ${invalidUrls.length ? "has-error" : ""}`}
          value={urlsText}
          onChange={(event) => {
            setUrlsText(event.target.value);
            setProbe(null);
            setProbeError(null);
          }}
          onKeyDown={(event) => {
            if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
              event.preventDefault();
              void submit();
            }
          }}
          placeholder={"https://example.com/model.safetensors\\nhttps://example.com/dataset.zip"}
          spellCheck={false}
          autoFocus
          rows={5}
        />
        {invalidUrls.length > 0 ? (
          <p className="field-error">
            <Icon name="warning" size={14} />
            有 {invalidUrls.length} 行不是有效的 HTTP(S) 链接：{invalidUrls[0].slice(0, 60)}
          </p>
        ) : (
          <div className="probe-row">
            {single ? (
              <button
                type="button"
                className="text-button"
                onClick={() => void runProbe()}
                disabled={probing || invalidUrls.length > 0}
              >
                <Icon name="spark" size={15} />
                {probing ? "正在探测服务器…" : "检测链接信息"}
              </button>
            ) : (
              <span className="field-hint">
                {urls.length > 1 ? "批量任务会按并发上限自动排队" : "支持从剪贴板粘贴多条链接"}
              </span>
            )}
            {probe && (
              <div className="probe-chip">
                <strong>{probe.filename}</strong>
                <span>{probe.totalSize ? formatBytes(probe.totalSize) : "大小未知"}</span>
                <span>{probe.supportsRange ? "支持分段续传" : "单流下载"}</span>
              </div>
            )}
            {probeError && <span className="field-error">{probeError}</span>}
          </div>
        )}
      </div>

      <div className="field-group">
        <div className="form-grid two">
          <div className="field-group compact-group">
            <label htmlFor="download-queue" className="field-label">
              目标队列
            </label>
            <select
              id="download-queue"
              className="input select"
              value={queueId}
              onChange={(event) => {
                const nextId = event.target.value;
                setQueueId(nextId);
                const selected = queues.find((queue) => queue.id === nextId);
                if (selected?.directory) setDirectory(selected.directory);
              }}
            >
              {queues.map((queue) => (
                <option key={queue.id} value={queue.id}>
                  {queue.name}
                  {queue.paused ? "（已暂停）" : ""} · {queue.concurrency} 路
                </option>
              ))}
            </select>
          </div>
          <label className="switch-row inline-switch add-category-toggle">
            <input
              type="checkbox"
              checked={autoCategory}
              onChange={(event) => setAutoCategory(event.target.checked)}
            />
            <span className="switch-track" aria-hidden="true">
              <span className="switch-thumb" />
            </span>
            <span>
              <strong>按类型自动归档</strong>
              <small>下载前按扩展名切换分类文件夹</small>
            </span>
          </label>
        </div>
      </div>

      <div className="field-group">
        <label htmlFor="download-directory" className="field-label">
          保存位置
        </label>
        <div className="input-with-button">
          <span className="input-leading">
            <Icon name="folder" size={17} />
          </span>
          <input
            id="download-directory"
            className="input has-leading"
            value={directory}
            onChange={(event) => setDirectory(event.target.value)}
            spellCheck={false}
          />
          <button type="button" className="button secondary compact" onClick={() => void pickDirectory()}>
            选择文件夹
          </button>
        </div>
      </div>

      <button
        type="button"
        className={`disclosure ${advanced ? "open" : ""}`}
        onClick={() => setAdvanced((value) => !value)}
        aria-expanded={advanced}
      >
        <Icon name="chevron" size={16} />
        高级选项
        <span>连接数、自适应、限速、请求头与重名处理</span>
      </button>

      {advanced && (
        <div className="advanced-panel">
          <div className="form-grid thirds">
            <div className="field-group compact-group">
              <label htmlFor="add-connections" className="field-label">
                连接数
              </label>
              <input
                id="add-connections"
                className="input"
                type="number"
                min={1}
                max={32}
                value={connections}
                onChange={(event) =>
                  setConnections(Math.max(1, Math.min(32, Number(event.target.value) || 1)))
                }
              />
            </div>
            <div className="field-group compact-group">
              <label htmlFor="add-rate" className="field-label">
                任务限速 <span>KB/s，0 跟随全局</span>
              </label>
              <input
                id="add-rate"
                className="input"
                inputMode="numeric"
                value={limitKb}
                onChange={(event) => setLimitKb(event.target.value.replace(/[^\d.]/g, ""))}
                placeholder="0"
              />
            </div>
            <div className="field-group compact-group">
              <label htmlFor="add-conflict" className="field-label">
                重名时
              </label>
              <select
                id="add-conflict"
                className="input select"
                value={conflict}
                onChange={(event) => setConflict(event.target.value as ConflictPolicy)}
              >
                <option value="rename">自动重命名</option>
                <option value="error">报错并保留原文件</option>
                <option value="skip">跳过，不下载</option>
                <option value="overwrite">覆盖原文件</option>
              </select>
            </div>
          </div>

          <label className="switch-row inline-switch">
            <input
              type="checkbox"
              checked={adaptive}
              onChange={(event) => setAdaptive(event.target.checked)}
            />
            <span className="switch-track" aria-hidden="true">
              <span className="switch-thumb" />
            </span>
            <span>
              <strong>自适应分段</strong>
              <small>测量各段速度，自动拆分慢段；服务器需支持 Range</small>
            </span>
          </label>

          <div className="field-group compact-group">
            <div className="field-label-row">
              <label htmlFor="add-headers" className="field-label">
                请求头
              </label>
              <span className="field-hint">每行一个 Name: value，仅保存在本机系统凭据库</span>
            </div>
            <textarea
              id="add-headers"
              className="textarea code-textarea"
              rows={2}
              value={headers}
              onChange={(event) => setHeaders(event.target.value)}
              placeholder={"Authorization: Bearer …\\nReferer: https://example.com/"}
              spellCheck={false}
            />
          </div>
          <div className="field-group compact-group">
            <div className="field-label-row">
              <label htmlFor="add-sha256" className="field-label">
                SHA-256
              </label>
              <span className="field-hint">
                {single ? "可选，下载完成后校验" : "仅单个链接可用"}
              </span>
            </div>
            <input
              id="add-sha256"
              className="input code-input"
              value={sha256}
              onChange={(event) => setSha256(event.target.value)}
              placeholder="可选的 64 位校验值"
              spellCheck={false}
              disabled={!single}
            />
          </div>
          {conflict === "overwrite" && (
            <p className="notice warning">
              <Icon name="warning" size={15} />
              覆盖模式会在校验完成后替换同名文件；原文件在下载完成前保持不变。
            </p>
          )}
        </div>
      )}

      {error && (
        <p className="notice error" role="alert">
          <Icon name="warning" size={16} />
          {error}
        </p>
      )}
    </Modal>
  );
}
