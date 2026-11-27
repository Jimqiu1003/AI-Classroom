import React, { useRef, useState } from "react";
import { formatTime } from "./WorkspaceTools";

export type ManualSegment = { id: string; start: number; text: string };

export function ManualNotes({
  initial,
  busy,
  save,
}: {
  initial: string;
  busy: boolean;
  save: (text: string, done: () => void) => void;
}) {
  const [text, setText] = useState(initial);
  const [status, setStatus] = useState("");
  return (
    <form onSubmit={(event) => { event.preventDefault(); save(text, () => setStatus("手动笔记已保存。")); }}>
      <label>
        手动笔记
        <textarea value={text} maxLength={64000} onChange={(event) => setText(event.target.value)} />
      </label>
      <button type="submit" disabled={busy || text === initial}>保存手动笔记</button>
      <p role="status">{status}</p>
    </form>
  );
}

export function ManualTranscript({
  segments,
  playhead,
  busy,
  save,
}: {
  segments: ManualSegment[];
  playhead: number;
  busy: boolean;
  save: (segment: string | null, start: number, text: string, done: () => void) => void;
}) {
  const [editing, setEditing] = useState<string | null>(null);
  const [timestamp, setTimestamp] = useState("0");
  const [text, setText] = useState("");
  const [status, setStatus] = useState("");
  const timestampInput = useRef<HTMLInputElement>(null);
  const start = timestamp.trim() ? Number(timestamp) : NaN;

  return (
    <details>
      <summary>手动转录</summary>
      <ol>
        {segments.slice().sort((a, b) => a.start - b.start).map((entry) => (
          <li key={entry.id}>
            <p>{formatTime(entry.start)} · {entry.text}</p>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setEditing(entry.id);
                setTimestamp(String(entry.start));
                setText(entry.text);
                timestampInput.current?.focus();
              }}
            >
              编辑 {formatTime(entry.start)} 的片段
            </button>
          </li>
        ))}
      </ol>
      <form onSubmit={(event) => {
        event.preventDefault();
        if (!Number.isFinite(start) || !text.trim()) return;
        save(editing, start, text, () => {
          setText("");
          timestampInput.current?.focus();
          setStatus("手动转录已保存。");
          setEditing(null);
        });
      }}>
        <label>
          时间（秒）
          <input ref={timestampInput} type="number" min="0" max="86400" step="0.1" required value={timestamp}
            onChange={(event) => setTimestamp(event.target.value)} />
        </label>
        <button type="button" disabled={busy} onClick={() => setTimestamp(String(Math.round(playhead * 10) / 10))}>
          使用播放位置
        </button>
        <label>
          转录内容
          <textarea required maxLength={4000} value={text} onChange={(event) => setText(event.target.value)} />
        </label>
        <button type="submit" disabled={busy || !text.trim()}>
          {editing ? "保存片段修改" : "新增手动转录片段"}
        </button>
        {editing && (
          <button type="button" disabled={busy} onClick={() => {
            timestampInput.current?.focus();
            setEditing(null);
            setText("");
          }}>取消编辑</button>
        )}
        <p role="status">{status}</p>
      </form>
    </details>
  );
}
