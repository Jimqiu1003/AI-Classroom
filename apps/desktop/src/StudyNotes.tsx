import React from "react";
import type { Asset, Attachment, Lesson, Note, StudyNote } from "./types";
import {
  labels,
  noteKey,
  notes,
  reading,
  rows,
  sourceLocation,
  summarySources,
} from "./lib/lesson";

/** App 提供的行为回调，笔记卡片只负责渲染。 */
export type LessonActions = {
  ask: (text: string, image?: Attachment | null, draft?: string) => void;
  run: (fn: () => Promise<unknown>) => void;
  edit: (l: Lesson, key: string, value: string) => Promise<unknown>;
  showSource: (l: Lesson, a: Asset, index: number) => void;
  onCopied: (lesson: string, message: string) => void;
};

export function StudyActions({
  lesson,
  text,
  sources,
  actions,
}: {
  lesson: Lesson;
  text: string;
  sources: { asset: Asset; source: Note }[];
  actions: LessonActions;
}) {
  const excerpt = [
    "知识点：" + text.slice(0, 1600),
    ...sources
      .slice(0, 2)
      .map(({ asset, source }) => {
        const row = rows(lesson, asset)[source.source];
        const excerpt = reading(lesson, asset, source.source).slice(0, 500);
        return excerpt
          ? "来源摘录（" +
              asset.name +
              " · " +
              sourceLocation(row) +
              "）：" +
              excerpt
          : "";
      })
      .filter(Boolean),
  ].join("\n\n");
  const prompt = "请把这个知识点再讲一遍，分步骤解释，并保留英文术语。";
  async function copy() {
    try {
      await navigator.clipboard.writeText(prompt + "\n\n" + excerpt);
      actions.onCopied(lesson.id, "已复制精选上下文，可粘贴到 GPT。");
    } catch {
      actions.ask(excerpt, null, prompt);
      actions.onCopied(lesson.id, "剪贴板不可用，请在答疑面板手动复制材料。");
    }
  }
  return (
    <div className="inline-actions">
      <button className="primary" onClick={() => actions.ask(excerpt, null, prompt)}>
        让 AI 再讲一遍
      </button>
      <button
        onClick={() =>
          actions.ask(excerpt, null, "请给一个例子，并逐步说明它如何应用这个知识点。")
        }
      >
        举个例子
      </button>
      <button
        onClick={() =>
          actions.ask(
            excerpt,
            null,
            "请给我一道针对这个知识点的练习题，先给题目与提示。",
          )
        }
      >
        出一道练习题
      </button>
      <button onClick={copy}>复制精选上下文到 GPT</button>
    </div>
  );
}

export function CuratedNote({
  lesson,
  item,
  actions,
}: {
  lesson: Lesson;
  item: StudyNote;
  actions: LessonActions;
}) {
  const sources = summarySources(lesson, item.sources);
  return (
    <article>
      {item.kind &&
        !["overview", "task", "uncertainty"].includes(item.kind) && (
          <strong>{labels[item.kind]}</strong>
        )}
      <p className="study-note-text">{item.text}</p>
      {item.kind !== "overview" &&
        item.kind !== "task" &&
        item.kind !== "uncertainty" && (
          <StudyActions
            lesson={lesson}
            text={item.text}
            sources={sources}
            actions={actions}
          />
        )}
      {sources.length > 0 ? (
        <details>
          <summary>查看来源</summary>
          <div className="inline-actions">
            {sources.map(({ ref, asset, source }) => (
              <button
                key={ref}
                onClick={() => actions.showSource(lesson, asset, source.source)}
              >
                来源 · {asset.name}{" "}
                {sourceLocation(rows(lesson, asset)[source.source])}
              </button>
            ))}
          </div>
          {sources.map(({ ref, asset, source }) => {
            if (source.kind === "task" && item.kind === "task")
              return (
                <NoteItem
                  key={ref + "/note"}
                  lesson={lesson}
                  asset={asset}
                  note={source}
                  showEvidence={false}
                  actions={actions}
                />
              );
            const key = noteKey(asset, source);
            const text = lesson.edits[key] ?? source.text;
            return (
              <button
                key={ref + "/revise"}
                onClick={() => {
                  const next = prompt("修订来源笔记", text);
                  if (next) actions.run(() => actions.edit(lesson, key, next));
                }}
              >
                修订笔记 · {asset.name}
              </button>
            );
          })}
        </details>
      ) : (
        <small>来源资料或笔记索引缺失</small>
      )}
    </article>
  );
}

export function NoteItem({
  lesson,
  asset,
  note: entry,
  showEvidence = true,
  actions,
}: {
  lesson: Lesson;
  asset: Asset;
  note: Note;
  showEvidence?: boolean;
  actions: LessonActions;
}) {
  const key = noteKey(asset, entry),
    text = lesson.edits[key] ?? entry.text,
    r = rows(lesson, asset)[entry.source];
  return (
    <article id={asset.id + "-note-" + notes(lesson, asset).indexOf(entry)}>
      <strong>{labels[entry.kind]}</strong>
      <p>{text}</p>
      {entry.kind !== "task" && entry.kind !== "uncertainty" && (
        <StudyActions
          lesson={lesson}
          text={text}
          sources={[{ asset, source: entry }]}
          actions={actions}
        />
      )}
      {showEvidence && (
        <button onClick={() => actions.showSource(lesson, asset, entry.source)}>
          来源 · {asset.name} {sourceLocation(r)}
        </button>
      )}
      <button
        onClick={() => {
          let v = prompt("修订内容", text);
          if (v) actions.run(() => actions.edit(lesson, key, v));
        }}
      >
        修订
      </button>
      {entry.kind === "task" && (
        <select
          aria-label="任务状态"
          value={lesson.edits[key + "/status"] ?? "待确认"}
          onChange={(e) =>
            actions.run(() => actions.edit(lesson, key + "/status", e.target.value))
          }
        >
          {["待确认", "已确认", "已完成"].map((x) => (
            <option key={x}>{x}</option>
          ))}
        </select>
      )}
    </article>
  );
}
