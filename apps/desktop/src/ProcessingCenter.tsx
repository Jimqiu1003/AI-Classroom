import React from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Lesson, ProcessingSignal } from "./types";
import { StatusDetails } from "./WorkspaceTools";

/** 处理中心：排队、待处理与最近完成，以及终止/优先级操作。 */
export function ProcessingCenter({
  queueStatus,
  setQueueStatus,
  running,
  waiting,
  finished,
  lessonItem,
  busy,
  run,
  queueLesson,
  localOffer,
  signal,
}: {
  queueStatus: string;
  setQueueStatus: (value: string) => void;
  running: Lesson[];
  waiting: Lesson[];
  finished: Lesson[];
  lessonItem: (l: Lesson) => React.ReactNode;
  busy: boolean;
  run: (fn: () => Promise<unknown>) => void;
  queueLesson: (l: Pick<Lesson, "id" | "assets">, local?: boolean) => Promise<void>;
  localOffer: string;
  signal: ProcessingSignal;
}) {
  return (
    <>
      <h2>处理中心</h2>
      <p className="page-lede">排队中的任务、需要处理的课堂，以及最近完成的结果。</p>
      <p role="status">{queueStatus}</p>
      {[
        ["排队与运行", running],
        ["需处理", waiting],
        ["最近完成", finished.slice(0, 10)],
      ].map(([label, list]) => (
        <div key={label as string} className="queue-section">
          <h3>{label as string}</h3>
          {!(list as Lesson[]).length && <p className="empty-hint">暂无课堂</p>}
          {(list as Lesson[]).map((l) => (
            <div key={l.id} className="lesson-entry">
              {lessonItem(l)}
              <StatusDetails lesson={l} signal={signal} />
              {l.queued && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    if (!confirm("终止「" + l.title + "」的处理？原始资料、笔记和已保存的进度会保留。")) return;
                    void run(async () => {
                      await invoke("stop_job", { id: l.id });
                      setQueueStatus(l.title + " 已请求终止。");
                    });
                  }}
                >终止「{l.title}」</button>
              )}
              {l.queued && !l.active_step && (
                <button
                  type="button"
                  aria-disabled={busy || (l.job_priority ?? 1) === 3}
                  onClick={() => run(async () => {
                    if ((l.job_priority ?? 1) === 3) return;
                    await invoke("set_job_priority", { id: l.id, priority: 3 });
                    setQueueStatus(l.title + " 已提高优先级。");
                  })}
                >
                  提高「{l.title}」的优先级
                </button>
              )}
              {!l.queued && l.status !== "完成" && (
                <button
                  disabled={busy}
                  onClick={() => run(() => queueLesson(l))}
                >
                  {l.status?.startsWith("处理暂停") || l.status === "已终止"
                    ? "重试处理"
                    : "处理课堂"}
                </button>
              )}
              {localOffer === l.id && (
                <button
                  disabled={busy}
                  onClick={() => run(() => queueLesson(l, true))}
                >
                  改为本地处理
                </button>
              )}
            </div>
          ))}
        </div>
      ))}
    </>
  );
}
