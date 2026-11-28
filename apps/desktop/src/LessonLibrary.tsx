import React from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Lesson } from "./types";
import { reading, rows } from "./lib/lesson";
import { notesMarkdown } from "./lib/notesMarkdown";
import { formatTime as stamp } from "./WorkspaceTools";

/** 课堂列表里的一行：标题、状态与（可选）快捷操作。 */
export function LessonItem({
  lesson,
  tools = false,
  pick,
  busy,
  run,
}: {
  lesson: Lesson;
  tools?: boolean;
  pick: (l: Lesson) => void;
  busy: boolean;
  run: (fn: () => Promise<unknown>) => void;
}) {
  return (
    <article className="library-row">
      <div>
        <button className="link-button" onClick={() => pick(lesson)}>
          {lesson.title}
        </button>
        <small>
          {lesson.course} · {lesson.date}
        </small>
      </div>
      <span className="status-label">{lesson.status ?? "待处理"}</span>
      {tools && <LessonTools lesson={lesson} busy={busy} run={run} />}
    </article>
  );
}

/** 「更多操作」折叠区：重命名、导出、归档与移除。 */
export function LessonTools({
  lesson,
  busy,
  run,
}: {
  lesson: Lesson;
  busy: boolean;
  run: (fn: () => Promise<unknown>) => void;
}) {
  function setArchivedState(l: Lesson) {
    run(() =>
      invoke("archive_lesson", { id: l.id, archive: !l.archived_at }),
    );
  }

  return (
    <details className="lesson-tools">
      <summary>更多操作</summary>
      <div className="inline-actions">
        <button
          onClick={() => {
            const title = prompt("课堂标题", lesson.title);
            if (title)
              run(() => invoke("rename_lesson", { id: lesson.id, title }));
          }}
        >
          重命名
        </button>
        <button
          onClick={() =>
            run(() => invoke("export_text", { text: notesMarkdown(lesson) }))
          }
        >
          导出笔记
        </button>
        <button
          onClick={() =>
            run(() =>
              invoke("export_text", {
                text: lesson.assets
                  .filter((a) => a.kind === "audio")
                  .flatMap((a) => [
                    a.name,
                    ...rows(lesson, a).map(
                      (r, i) => stamp(r.start ?? 0) + " " + reading(lesson, a, i),
                    ),
                  ])
                  .join("\n"),
              }),
            )
          }
        >
          导出转录
        </button>
        <button
          disabled={busy || lesson.queued}
          onClick={() => setArchivedState(lesson)}
        >
          {lesson.archived_at ? "恢复课堂" : "归档课堂"}
        </button>
        {lesson.queued && <small>等待处理结束后可归档</small>}
        <button
          className="danger"
          disabled={busy || lesson.queued}
          onClick={() => {
            if (confirm("从课堂库移除本节课？可在设置中恢复，资料和笔记会保留。"))
              run(() => invoke("delete_lesson", { id: lesson.id }));
          }}
        >
          移除课堂
        </button>
      </div>
    </details>
  );
}
