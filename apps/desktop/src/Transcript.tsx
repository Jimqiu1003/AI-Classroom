import React from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Asset, Editing, Lesson } from "./types";
import { displaySpeaker, reading, rows, speakerIds } from "./lib/lesson";
import { formatTime as stamp } from "./WorkspaceTools";

/** 转录段落视图：搜索、跟随播放、说话人与逐段修订。 */
export function Transcript({
  lesson,
  asset,
  original,
  search,
  focusedRow,
  font,
  follow,
  editing,
  busy,
  setSearch,
  setOriginal,
  setFollow,
  setEditing,
  beginEditing,
  closeEditor,
  showSource,
  ask,
  run,
  edit,
}: {
  lesson: Lesson;
  asset: Asset;
  original: boolean;
  search: string;
  focusedRow: number;
  font: number;
  follow: boolean;
  editing: Editing;
  busy: boolean;
  setSearch: (value: string) => void;
  setOriginal: (value: boolean) => void;
  setFollow: (value: boolean) => void;
  setEditing: (value: Editing) => void;
  beginEditing: (key: string, value: string, trigger: HTMLElement) => void;
  closeEditor: () => void;
  showSource: (l: Lesson, a: Asset, index: number) => void;
  ask: (text: string) => void;
  run: (fn: () => Promise<unknown>) => void;
  edit: (l: Lesson, key: string, value: string) => Promise<unknown>;
}) {
  const entries = rows(lesson, asset);
  const visible = entries.flatMap((r, i) => {
    const text = original ? r.text : reading(lesson, asset, i);
    const ids = speakerIds(lesson, asset, r);
    return !search.trim() ||
      text.toLowerCase().includes(search.trim().toLowerCase())
      ? [{ r, i, text, ids, speaker: displaySpeaker(lesson, asset, i, ids) }]
      : [];
  });
  const paragraphs: (typeof visible)[] = [];
  for (const row of visible) {
    const group = paragraphs.at(-1);
    const prev = group?.at(-1);
    if (
      !original &&
      !search.trim() &&
      prev &&
      group &&
      group.length < 4 &&
      prev.speaker === row.speaker &&
      prev.ids.join() === row.ids.join() &&
      prev.i + 1 === row.i &&
      !prev.r.uncertain &&
      !row.r.uncertain &&
      row.r.start != null &&
      prev.r.end != null &&
      row.r.start - prev.r.end < 2 &&
      !/[.!?。！？]$/.test(prev.text.trim()) &&
      group.reduce((n, item) => n + item.text.length, row.text.length) < 720
    ) {
      group.push(row);
    } else {
      paragraphs.push([row]);
    }
  }
  return (
    <>
      <div className="inline-actions">
        <label className="transcript-search">
          搜索当前录音
          <input
            type="search"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
        </label>
        <button
          aria-pressed={original}
          onClick={() => setOriginal(!original)}
        >
          原始识别
        </button>
        <label>
          <input
            type="checkbox"
            checked={follow}
            onChange={(e) => setFollow(e.target.checked)}
          />{" "}
          跟随播放
        </label>
      </div>
      {search.trim() && <p>{visible.length} 个匹配片段</p>}
      {!entries.length && <p>该录音的转录尚未保存。</p>}
      <div className="reading-column" style={{ fontSize: font }}>
        {paragraphs.map((group) => (
          <article className="transcript-paragraph" key={group[0].i}>
            <small>{group[0].speaker}</small>
            <p>
              {group.map((entry) => (
                <React.Fragment key={entry.i}>
                  <span
                    id={asset.id + "-" + entry.i}
                    tabIndex={-1}
                    className={
                      entry.i === focusedRow ? "playing-cue" : undefined
                    }
                  >
                    {entry.text}
                  </span>{" "}
                </React.Fragment>
              ))}
            </p>
            {group.some((entry) => entry.r.uncertain) && (
              <p className="status-label">含待核对片段</p>
            )}
            {group.some((entry) => entry.ids.length > 1) && (
              <p className="status-label">可能涉及多位说话人</p>
            )}
            <details open={search.trim() ? true : undefined}>
              <summary>来源与修订</summary>
              {group.map(({ r, i, ids }) => {
                const key = asset.id + "/row/" + i;
                const alternative = (
                  lesson.results[asset.id + "/verify"] as
                    { alternatives?: Record<number, string> } | undefined
                )?.alternatives?.[i];
                return (
                  <div key={i} className="segment-controls">
                    <div className="inline-actions">
                      <button
                        className="timestamp"
                        disabled={r.start == null}
                        onClick={() => showSource(lesson, asset, i)}
                      >
                        {r.start == null ? "时间缺失" : stamp(r.start)}
                      </button>
                      <button
                        disabled={busy || lesson.queued}
                        onClick={(event) =>
                          beginEditing(
                            key,
                            reading(lesson, asset, i),
                            event.currentTarget,
                          )
                        }
                      >
                        修订转录
                      </button>
                      <button onClick={() => ask(reading(lesson, asset, i))}>
                        就此提问
                      </button>
                      <button
                        disabled={busy || lesson.queued}
                        onClick={(event) => {
                          const trigger = event.currentTarget;
                          run(async () => {
                            const value = await invoke<string>(
                              "review_segment",
                              { id: lesson.id, aid: asset.id, index: i },
                            );
                            beginEditing(key, value, trigger);
                          });
                        }}
                      >
                        二次识别
                      </button>
                      {ids.map((id) => (
                        <button
                          key={id}
                          disabled={busy || lesson.queued}
                          onClick={() => {
                            const value = prompt(
                              "确认说话人",
                              lesson.edits[asset.id + "/" + id] ?? id,
                            );
                            if (value)
                              run(() => edit(lesson, asset.id + "/" + id, value));
                          }}
                        >
                          {lesson.edits[asset.id + "/" + id] ?? id}
                        </button>
                      ))}
                      <button
                        disabled={busy || lesson.queued}
                        onClick={() => {
                          const speakerKey = asset.id + "/speaker-row/" + i;
                          const value = prompt(
                            "此片段说话人",
                            lesson.edits[speakerKey] ?? "",
                          );
                          if (value) run(() => edit(lesson, speakerKey, value));
                        }}
                      >
                        修正此段归属
                      </button>
                    </div>
                    {alternative && <p>第二引擎复核 · {alternative}</p>}
                    {editing?.key === key && (
                      <form
                        onSubmit={(event) => {
                          event.preventDefault();
                          const value = editing.value.trim();
                          if (value)
                            run(async () => {
                              await edit(lesson, key, value);
                              closeEditor();
                            });
                        }}
                      >
                        <p>原始识别 · {r.text}</p>
                        <label>
                          修订内容
                          <textarea
                            autoFocus
                            value={editing.value}
                            onChange={(e) =>
                              setEditing({ key, value: e.target.value })
                            }
                            required
                          />
                        </label>
                        <button type="submit" disabled={busy}>
                          保存修订
                        </button>{" "}
                        <button type="button" onClick={closeEditor}>
                          取消修订
                        </button>
                      </form>
                    )}
                  </div>
                );
              })}
            </details>
          </article>
        ))}
      </div>
    </>
  );
}
