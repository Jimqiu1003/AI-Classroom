import React from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Catalog, StorageCandidate } from "./types";
import type { SettingsState } from "./hooks/useSettingsData";

/** 「数据与存储」：切换/备份/恢复课堂库与已移除课堂。 */
export function StorageSettings({
  data,
  busy,
  settings,
}: {
  data: Catalog;
  busy: boolean;
  settings: SettingsState;
}) {
  const {
    removed,
    setRemoved,
    removedSummary,
    storageCandidate,
    setStorageCandidate,
    storageStatus,
    setStorageStatus,
    storagePicker,
    storagePrompt,
    storageAction,
  } = settings;
  return (
    <div className="settings-group">
      <h3>数据与存储</h3>
      <p>应用版本 {data.version ?? "读取中"}</p>
      <p>数据目录 · {data.root}</p>
      <hr className="settings-divider" />
      <button
        ref={storagePicker}
        disabled={busy || data.storage?.overridden}
        onClick={() =>
          storageAction(async () => {
            const folder = await invoke<string | null>("choose_data");
            if (!folder) return;
            const candidate = await invoke<StorageCandidate>("inspect_data", { path: folder });
            setStorageCandidate(candidate);
            setStorageStatus("已检查所选目录，请确认切换。");
          })
        }
      >
        选择数据根目录
      </button>
      <hr className="settings-divider" />
      {storageCandidate && (
        <fieldset>
          <legend>确认切换课堂库</legend>
          <p ref={storagePrompt} tabIndex={-1}>
            {storageCandidate.kind === "existing" ? "使用已有课堂库" : "在空目录创建课堂库"} · {storageCandidate.path}
          </p>
          <button
            disabled={busy}
            onClick={() =>
              storageAction(async () => {
                await invoke("stage_data", {
                  path: storageCandidate.path,
                  initialize: storageCandidate.kind === "empty",
                });
                setStorageCandidate(null);
                setStorageStatus("切换已安排，下次启动时生效。");
              }, true)
            }
          >
            确认，下次启动时切换
          </button>
          <button
            disabled={busy}
            onClick={() => {
              setStorageCandidate(null);
              setStorageStatus("已取消本次选择。");
              requestAnimationFrame(() => storagePicker.current?.focus());
            }}
          >
            取消
          </button>
        </fieldset>
      )}
      {data.storage?.overridden && <p>当前数据目录由启动参数指定。</p>}
      {data.storage?.message && <p>{data.storage.message}</p>}
      {data.storage?.pending && (
        <>
          <p>等待重启 · {data.storage.pending}</p>
          <button
            disabled={busy || data.storage.overridden}
            onClick={() =>
              storageAction(async () => {
                await invoke("cancel_data_switch");
                setStorageStatus("已撤销待切换的课堂库。");
              }, true)
            }
          >
            撤销待切换
          </button>
        </>
      )}
      <button
        disabled={busy}
        onClick={() =>
          storageAction(async () => {
            const folder = await invoke<string | null>("backup_data");
            if (folder) setStorageStatus("已备份课堂库到 " + folder);
          })
        }
      >
        备份课堂库
      </button>
      <button
        disabled={busy}
        onClick={() =>
          storageAction(async () => {
            const folder = await invoke<string | null>("restore_data");
            if (!folder) return;
            setStorageStatus("已恢复到新目录 · " + folder);
            if (!data.storage?.overridden) {
              const candidate = await invoke<StorageCandidate>("inspect_data", { path: folder });
              setStorageCandidate(candidate);
            }
          })
        }
      >
        恢复到新目录
      </button>
      <hr className="settings-divider" />
      <details>
        <summary ref={removedSummary}>已移除的课堂</summary>
        {removed.length === 0 && <p>没有可恢复的课堂。</p>}
        <ul>
          {removed.map((entry) => (
            <li key={entry.id}>
              <span>{entry.title || "未命名课堂"} · {entry.removed_at}</span>{" "}
              <button
                type="button"
                disabled={busy}
                onClick={() =>
                  storageAction(async () => {
                    await invoke("restore_lesson", { id: entry.id });
                    setRemoved((entries) => entries.filter((item) => item.id !== entry.id));
                    setStorageStatus("课堂已恢复。");
                    requestAnimationFrame(() => {
                      if (document.activeElement === document.body) removedSummary.current?.focus();
                    });
                  })
                }
              >
                恢复 {entry.title || "未命名课堂"}
              </button>
            </li>
          ))}
        </ul>
      </details>
      <p className="settings-hint" role="status">{storageStatus}</p>
      <p className="settings-hint">
        切换数据目录需要重启，文件保留在当前所在位置。课堂详情的更多操作可导出笔记和转录。
      </p>
    </div>
  );
}
