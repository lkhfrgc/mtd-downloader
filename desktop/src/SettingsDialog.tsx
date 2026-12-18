import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, messageOf } from "./api";
import { Icon } from "./icons";
import { Modal } from "./Modal";
import type { ConflictPolicy, Settings } from "./types";

export function SettingsDialog({
  settings,
  onClose,
  onSaved,
  onToast,
}: {
  settings: Settings;
  onClose: () => void;
  onSaved: (settings: Settings) => void;
  onToast: (message: string) => void;
}) {
  const [downloadDir, setDownloadDir] = useState(settings.downloadDir);
  const [connections, setConnections] = useState(settings.defaultConnections);
  const [adaptive, setAdaptive] = useState(settings.adaptive);
  const [maxConcurrent, setMaxConcurrent] = useState(settings.maxConcurrent);
  const [rateKb, setRateKb] = useState(
    settings.globalRateLimit ? String(Number((settings.globalRateLimit / 1024).toFixed(2))) : "0",
  );
  const [closeToTray, setCloseToTray] = useState(settings.closeToTray);
  const [notifications, setNotifications] = useState(settings.notifications);
  const [autoResume, setAutoResume] = useState(settings.autoResume);
  const [conflict, setConflict] = useState<ConflictPolicy>(settings.defaultConflict);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const pickDirectory = async () => {
    const picked = await open({
      directory: true,
      multiple: false,
      defaultPath: downloadDir || settings.downloadDir,
      title: "选择默认下载文件夹",
    });
    if (typeof picked === "string") setDownloadDir(picked);
  };

  const save = async () => {
    if (saving) return;
    const kbps = Number(rateKb || "0");
    if (!Number.isFinite(kbps) || kbps < 0 || kbps > 10_485_760) {
      setError("全局限速必须是 0 到 10485760 KB/s 之间的数字。");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const updated = await api.updateSettings({
        downloadDir: downloadDir.trim() || settings.downloadDir,
        defaultConnections: Math.max(1, Math.min(32, connections)),
        adaptive,
        maxConcurrent: Math.max(1, Math.min(16, maxConcurrent)),
        globalRateLimit: Math.round(kbps * 1024),
        closeToTray,
        notifications,
        defaultConflict: conflict,
        autoResume,
      });
      onSaved(updated);
      onToast("设置已保存");
      onClose();
    } catch (failure) {
      setError(messageOf(failure));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      eyebrow="PREFERENCES"
      title="设置"
      description="默认值会用于新任务；全局限速与并发数会立即生效。"
      onClose={onClose}
      footer={
        <>
          <div className="modal-foot-note">
            <Icon name="box" size={15} />
            设置与任务历史保存在本机的应用数据目录
          </div>
          <button type="button" className="button secondary" onClick={onClose}>
            取消
          </button>
          <button type="button" className="button primary" disabled={saving} onClick={() => void save()}>
            {saving ? "正在保存…" : "保存设置"}
          </button>
        </>
      }
    >
      <div className="settings-section">
        <h3>下载行为</h3>
        <div className="field-group">
          <label htmlFor="settings-dir" className="field-label">
            默认保存位置
          </label>
          <div className="input-with-button">
            <span className="input-leading">
              <Icon name="folder" size={17} />
            </span>
            <input
              id="settings-dir"
              className="input has-leading"
              value={downloadDir}
              onChange={(event) => setDownloadDir(event.target.value)}
              spellCheck={false}
            />
            <button type="button" className="button secondary compact" onClick={() => void pickDirectory()}>
              选择文件夹
            </button>
          </div>
        </div>
        <div className="form-grid thirds">
          <div className="field-group compact-group">
            <label htmlFor="settings-connections" className="field-label">
              默认连接数
            </label>
            <input
              id="settings-connections"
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
            <label htmlFor="settings-concurrent" className="field-label">
              同时下载任务数
            </label>
            <input
              id="settings-concurrent"
              className="input"
              type="number"
              min={1}
              max={16}
              value={maxConcurrent}
              onChange={(event) =>
                setMaxConcurrent(Math.max(1, Math.min(16, Number(event.target.value) || 1)))
              }
            />
          </div>
          <div className="field-group compact-group">
            <label htmlFor="settings-rate" className="field-label">
              全局限速 <span>KB/s，0 不限速</span>
            </label>
            <input
              id="settings-rate"
              className="input"
              inputMode="numeric"
              value={rateKb}
              onChange={(event) => setRateKb(event.target.value.replace(/[^\d.]/g, ""))}
            />
          </div>
        </div>
        <div className="form-grid two">
          <div className="field-group compact-group">
            <label htmlFor="settings-conflict" className="field-label">
              新任务默认重名处理
            </label>
            <select
              id="settings-conflict"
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
          <div className="setting-toggle-pair">
            <Toggle
              checked={adaptive}
              onChange={setAdaptive}
              title="默认自适应分段"
              hint="新任务默认启用慢段拆分"
            />
          </div>
        </div>
      </div>

      <div className="settings-section">
        <h3>应用与通知</h3>
        <div className="settings-toggles">
          <Toggle
            checked={closeToTray}
            onChange={setCloseToTray}
            title="关闭窗口时留在托盘"
            hint="下载不会中断；可从托盘图标重新打开或退出"
          />
          <Toggle
            checked={notifications}
            onChange={setNotifications}
            title="完成后发送系统通知"
            hint="窗口在后台时提醒下载结果"
          />
          <Toggle
            checked={autoResume}
            onChange={setAutoResume}
            title="启动时自动继续未完成任务"
            hint="上次离开时正在下载的任务会自动恢复；手动暂停的不受影响"
          />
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

function Toggle({
  checked,
  onChange,
  title,
  hint,
}: {
  checked: boolean;
  onChange: (value: boolean) => void;
  title: string;
  hint: string;
}) {
  return (
    <label className="switch-row">
      <input type="checkbox" checked={checked} onChange={(event) => onChange(event.target.checked)} />
      <span className="switch-track" aria-hidden="true">
        <span className="switch-thumb" />
      </span>
      <span>
        <strong>{title}</strong>
        <small>{hint}</small>
      </span>
    </label>
  );
}
