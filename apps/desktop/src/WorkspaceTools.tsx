import React, { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export function formatTime(value: number) {
  const seconds = Math.max(0, Math.floor(Number.isFinite(value) ? value : 0));
  const minutes = Math.floor(seconds / 60);
  const clock = String(seconds % 60).padStart(2, "0");
  return minutes < 60
    ? `${minutes}:${clock}`
    : `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, "0")}:${clock}`;
}

type NoteEvent = {
  at: string;
  event: "start" | "request" | "retry" | "batch_done" | "failed" | "done";
  completed: number;
  total: number;
};

function NotesProgress({
  id,
  asset,
  active,
}: {
  id: string;
  asset: string;
  active: boolean;
}) {
  const [entries, setEntries] = useState<NoteEvent[]>([]);
  const [available, setAvailable] = useState(true);
  const [now, setNow] = useState(Date.now);

  useEffect(() => {
    let disposed = false;
    async function poll() {
      try {
        const events = await invoke<NoteEvent[]>("notes_progress", {
          id,
          asset,
        });
        if (!disposed) {
          setEntries(events);
          setAvailable(true);
        }
      } catch {
        if (!disposed) setAvailable(false);
      } finally {
        if (!disposed) setNow(Date.now());
      }
    }
    void poll();
    const timer = active ? window.setInterval(poll, 1200) : undefined;
    return () => {
      disposed = true;
      window.clearInterval(timer);
    };
  }, [id, asset, active]);

  const latest = entries.at(-1);
  const waiting =
    active && (latest?.event === "request" || latest?.event === "retry");
  const phase = (entry: NoteEvent) => {
    switch (entry.event) {
      case "start":
        return "开始生成笔记";
      case "request":
        return "等待模型回复";
      case "retry":
        return "返回格式有误，正在重试";
      case "batch_done":
        return "已接收并校验回复";
      case "failed":
        return "批次失败";
      case "done":
        return "全部批次已完成";
    }
  };

  return (
    <div className="audio-progress">
      <p>
        {latest ? (
          <>
            笔记批次 {latest.completed} / {latest.total} · {phase(latest)}
            {waiting && (
              <>
                {" "}
                · 第 {latest.completed + 1} 批 · 已等待{" "}
                {formatTime((now - Date.parse(latest.at)) / 1000)}
              </>
            )}
          </>
        ) : available ? (
          "等待 Worker 上报笔记批次"
        ) : (
          "笔记进度暂不可用"
        )}
      </p>
      {active && (
        <progress
          aria-label="笔记批次进度"
          value={latest?.completed}
          max={latest?.total || 1}
        />
      )}
      {entries.length > 0 && (
        <details>
          <summary>本地批次日志</summary>
          <ol>
            {entries.map((entry, index) => (
              <li key={index}>
                {new Date(entry.at).toLocaleTimeString()} · {entry.completed} /{" "}
                {entry.total} · {phase(entry)}
              </li>
            ))}
          </ol>
        </details>
      )}
    </div>
  );
}

export function StatusDetails({
  lesson,
  signal,
}: {
  lesson: {
    id: string;
    status: string;
    active_step?: string;
    queued?: boolean;
    assets: { id: string; name: string; kind: string }[];
    summary?: unknown;
    results: Record<string, unknown>;
  };
  signal?: {
    lesson: string;
    asset: string;
    covered: number;
    duration: number;
  } | null;
}) {
  const captions = {
    asr: "转写与对齐",
    speakers: "区分说话人",
    verify: "复核转写",
    cleanup: "整理转录",
    vision: "分析课件",
    notes: "生成笔记",
  };
  const groups = lesson.assets.map((asset) => ({
    ...asset,
    stages: (asset.kind === "audio"
      ? ["asr", "speakers", "verify", "cleanup", "notes"]
      : ["vision", "notes"]) as (keyof typeof captions)[],
  }));
  const total = groups.reduce((sum, group) => sum + group.stages.length, 1);
  const completed = groups.reduce(
    (sum, asset) =>
      sum +
      asset.stages.filter(
        (stage) => lesson.results[`${asset.id}/${stage}`] != null,
      ).length,
    lesson.summary == null ? 0 : 1,
  );
  const failed = lesson.status?.startsWith("处理暂停");
  const statusOf = (id: string, done: boolean) =>
    done
      ? "已完成"
      : lesson.active_step === id
        ? failed
          ? "失败"
          : lesson.queued
            ? "运行中"
            : "尚未完成"
        : "等待";
  const runningAsr =
    lesson.queued && !failed && lesson.active_step?.endsWith("/asr");
  const audio =
    runningAsr &&
    signal?.lesson === lesson.id &&
    lesson.active_step === signal.asset + "/asr"
      ? signal
      : null;
  const activeAudio = runningAsr
    ? groups.find((group) => group.id + "/asr" === lesson.active_step)
    : undefined;
  const notesAsset = groups.find(
    (group) => group.id + "/notes" === lesson.active_step,
  );
  return (
    <>
      {notesAsset && (
        <NotesProgress
          key={notesAsset.id}
          id={lesson.id}
          asset={notesAsset.id}
          active={Boolean(lesson.queued && !failed)}
        />
      )}
      <details className="processing-details">
        <summary>
          处理详情 · 已完成 {completed}/{total} 步
        </summary>
        {runningAsr && (
          <div className="audio-progress">
            <p>
              {activeAudio?.name} ·{" "}
              {audio
                ? `已处理录音 ${formatTime(audio.covered)} / ${formatTime(audio.duration)}`
                : "正在转写，等待可测音频进度"}
            </p>
            <progress
              aria-label="录音转写进度"
              value={audio?.covered}
              max={audio?.duration}
            />
          </div>
        )}
        {groups.map((group) => (
          <div key={group.id}>
            <strong>{group.name}</strong>
            <ol>
              {group.stages.map((stage) => {
                const key = `${group.id}/${stage}`;
                return (
                  <li key={stage}>
                    {captions[stage]} ·{" "}
                    {statusOf(key, lesson.results[key] != null)}
                  </li>
                );
              })}
            </ol>
          </div>
        ))}
        <p>整课笔记 · {statusOf("summary", lesson.summary != null)}</p>
      </details>
    </>
  );
}

export function WorkspacePanel({
  compact,
  title,
  close,
  children,
}: {
  compact: boolean;
  title: string;
  close: () => void;
  children: React.ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    const surface = dialog.current;
    if (surface && !surface.open) surface.showModal();
    heading.current?.focus();
    return () => {
      if (surface?.open) surface.close();
    };
  }, [compact, title]);

  const body = (
    <>
      <div className="panel-heading">
        <h3 id="workspace-panel-title" tabIndex={-1} ref={heading}>
          {title}
        </h3>
        <button onClick={close} aria-label={`关闭${title}`}>
          关闭
        </button>
      </div>
      {children}
    </>
  );
  return compact ? (
    <dialog
      className="workspace-drawer"
      ref={dialog}
      aria-labelledby="workspace-panel-title"
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
    >
      {body}
    </dialog>
  ) : (
    <aside
      className="workspace-panel"
      aria-labelledby="workspace-panel-title"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.stopPropagation();
          close();
        }
      }}
    >
      {body}
    </aside>
  );
}
