import React from "react";
import type { Lesson } from "./types";
import { noteKey, notes } from "./lib/lesson";
import { NoteItem, type LessonActions } from "./StudyNotes";

/** 作业页：把每个课堂里 kind=task 的笔记集中展示。 */
export function HomeworkView({
  lessons,
  actions,
}: {
  lessons: Lesson[];
  actions: LessonActions;
}) {
  return (
    <>
      <h2>课堂作业</h2>
      <p className="page-lede">跨课堂汇总的作业与要求，点条目可回到原课堂核对来源。</p>
      {lessons.map((l) => {
        const tasks = l.assets.flatMap((a) =>
          notes(l, a)
            .filter((n) => n.kind === "task")
            .map((n) => (
              <NoteItem
                key={noteKey(a, n)}
                lesson={l}
                asset={a}
                note={n}
                actions={actions}
              />
            )),
        );
        return (
          tasks.length > 0 && (
            <div key={l.id}>
              <h3>
                {l.course} · {l.title}
              </h3>
              {tasks}
            </div>
          )
        );
      })}
      {!lessons.some((l) =>
        l.assets.some((a) => notes(l, a).some((n) => n.kind === "task")),
      ) && <p>暂无已提取的任务。</p>}
    </>
  );
}
