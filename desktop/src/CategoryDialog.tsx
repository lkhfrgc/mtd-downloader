import { useEffect, useState } from "react";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { api, messageOf } from "./api";
import { Icon } from "./icons";
import { Modal } from "./Modal";
import type { Category } from "./types";

function emptyCategory(): Category {
  return {
    id: "",
    name: "新分类",
    directory: "",
    extensions: [],
  };
}

export function CategoryDialog({
  categories,
  onClose,
  onCategoriesChanged,
  onToast,
}: {
  categories: Category[];
  onClose: () => void;
  onCategoriesChanged: (categories: Category[]) => void;
  onToast: (message: string) => void;
}) {
  const initial = categories[0] ?? null;
  const [selectedId, setSelectedId] = useState(initial?.id ?? "");
  const [name, setName] = useState(initial?.name ?? "");
  const [directory, setDirectory] = useState(initial?.directory ?? "");
  const [extensionsText, setExtensionsText] = useState(initial?.extensions.join(", ") ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const select = (category: Category) => {
    setSelectedId(category.id);
    setName(category.name);
    setDirectory(category.directory);
    setExtensionsText(category.extensions.join(", "));
    setError(null);
  };

  const refresh = async (preferredId?: string) => {
    const next = await api.listCategories();
    onCategoriesChanged(next);
    const target = next.find((category) => category.id === (preferredId ?? selectedId)) ?? next[0];
    if (target) select(target);
    else {
      setSelectedId("");
      setName("");
      setDirectory("");
      setExtensionsText("");
    }
  };

  useEffect(() => {
    if (!selectedId && initial) select(initial);
    // Keep the draft untouched while the parent receives unrelated updates.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedId, categories]);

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

  const pickDirectory = async () => {
    const picked = await open({
      directory: true,
      multiple: false,
      defaultPath: directory || undefined,
      title: "选择此分类的保存文件夹",
    });
    if (typeof picked === "string") setDirectory(picked);
  };

  const extensions = extensionsText
    .split(/[\s,，;；]+/)
    .map((value) => value.trim().replace(/^\./, "").toLowerCase())
    .filter(Boolean);

  const save = () =>
    run(async () => {
      if (!name.trim()) throw new Error("分类名称不能为空。");
      if (!directory.trim()) throw new Error("请为分类选择保存文件夹。");
      if (extensions.length === 0) throw new Error("至少填写一个扩展名，例如 zip, 7z。");
      const saved = await api.saveCategory({
        id: selectedId,
        name: name.trim(),
        directory: directory.trim(),
        extensions: [...new Set(extensions)],
      });
      await refresh(saved.id);
      onToast("分类规则已保存");
    });

  const add = () =>
    run(async () => {
      const saved = await api.saveCategory(emptyCategory());
      await refresh(saved.id);
      onToast("已新建分类，请填写扩展名与文件夹");
    });

  const remove = () =>
    run(async () => {
      if (!selectedId) return;
      const accepted = await confirm(`删除分类「${name}」？已有任务的文件不会被移动。`, {
        title: "删除分类",
        kind: "warning",
      });
      if (!accepted) return;
      await api.deleteCategory(selectedId);
      await refresh();
      onToast("分类已删除");
    });

  return (
    <Modal
      title="自动分类"
      description="开启后，新任务会按文件扩展名自动选择保存位置；手动新建时仍可关闭本次自动分类。"
      onClose={() => {
        if (!busy) onClose();
      }}
      size="wide"
      footer={
        <>
          <div className="modal-foot-note">
            <Icon name="folder" size={15} />
            同一扩展名只能属于一个分类
          </div>
          <button
            type="button"
            className="button secondary"
            onClick={() => void add()}
            disabled={busy}
          >
            <Icon name="plus" size={15} />
            新建分类
          </button>
          <button
            type="button"
            className="button primary"
            onClick={() => void save()}
            disabled={busy || !selectedId}
          >
            {busy ? "正在保存…" : "保存分类"}
          </button>
        </>
      }
    >
      <div className="queue-manager">
        <div className="queue-list" aria-label="分类列表">
          {categories.map((category) => (
            <div
              key={category.id}
              className={`queue-list-item ${category.id === selectedId ? "active" : ""}`}
            >
              <button
                type="button"
                className="queue-select-button"
                onClick={() => select(category)}
              >
                <span className="queue-list-name">{category.name}</span>
                <span className="queue-list-summary">
                  {category.extensions.map((extension) => `.${extension}`).join("、")}
                </span>
              </button>
            </div>
          ))}
          {categories.length === 0 && (
            <div className="queue-list-empty">还没有分类规则，点击“新建分类”开始。</div>
          )}
        </div>
        {selectedId && (
          <div className="queue-edit-form">
            <div className="field-group compact-group">
              <label className="field-label" htmlFor="category-name">
                分类名称
              </label>
              <input
                id="category-name"
                className="input"
                maxLength={30}
                value={name}
                onChange={(event) => setName(event.target.value)}
              />
            </div>
            <div className="field-group compact-group">
              <label className="field-label" htmlFor="category-directory">
                保存位置
              </label>
              <div className="input-with-button">
                <input
                  id="category-directory"
                  className="input"
                  value={directory}
                  onChange={(event) => setDirectory(event.target.value)}
                  spellCheck={false}
                />
                <button
                  type="button"
                  className="button secondary compact"
                  onClick={() => void pickDirectory()}
                >
                  选择文件夹
                </button>
              </div>
            </div>
            <div className="field-group compact-group">
              <label className="field-label" htmlFor="category-extensions">
                文件扩展名 <span>用逗号或空格分隔，不带点也可以</span>
              </label>
              <input
                id="category-extensions"
                className="input"
                value={extensionsText}
                onChange={(event) => setExtensionsText(event.target.value)}
                placeholder="zip, 7z, rar"
                spellCheck={false}
              />
              <div className="extension-preview">
                {extensions.length > 0
                  ? extensions.map((extension) => (
                      <span key={extension}>.{extension}</span>
                    ))
                  : "例如：压缩包 → zip, 7z, rar"}
              </div>
            </div>
            <button
              type="button"
              className="button ghost compact danger-text"
              onClick={() => void remove()}
              disabled={busy}
            >
              <Icon name="trash" size={14} />
              删除此分类
            </button>
          </div>
        )}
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
