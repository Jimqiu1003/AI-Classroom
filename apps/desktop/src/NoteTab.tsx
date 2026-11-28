import React from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Lesson, StudyNote } from "./types";
import { labels, noteKey, notes, otherTaskNotes, reviewKinds, studyTopics, summarySources } from "./lib/lesson";
import { ManualNotes } from "./ManualLessonTools";
import { CuratedNote, NoteItem, type LessonActions } from "./StudyNotes";

/** 「笔记」tab：手动笔记、历史版本、作业、按主题分组的知识点。 */
export function NoteTab({
  lesson,
  busy,
  font,
  copyStatus,
  actions,
  run,
}: {
  lesson: Lesson;
  busy: boolean;
  font: number;
  copyStatus: { lesson: string; message: string } | null;
  actions: LessonActions;
  run: (fn: () => Promise<unknown>) => void;
}) {
  return (
    <div className="reading-column" style={{ fontSize: font }}>
      <ManualNotes
        key={lesson.id}
        initial={lesson.manual_notes ?? ""}
        busy={busy}
        save={(text, done) =>
          run(async () => {
            await invoke("save_manual_notes", { id: lesson.id, text });
            done();
          })
        }
      />
      {lesson.summary_dirty && lesson.summary && (
        <p>保留上次生成的笔记。重新处理成功后会发布新版。</p>
      )}
      {!!lesson.note_versions?.length && (
        <details>
          <summary>历史笔记</summary>
          {lesson.note_versions.slice().reverse().map((version, index) => (
            <details key={index}>
              <summary>{version.created_at || "较早版本 " + (index + 1)}</summary>
              <ul>
                {version.summary.map((item: StudyNote, noteIndex: number) => (
                  <li key={noteIndex}>
                    <p>{item.text}</p>
                    {summarySources({ ...lesson, summary_sources: version.sources ?? {} }, item.sources).map(({ ref, asset, source }) => (
                      <p key={ref}>{asset.name} · {source.text}</p>
                    ))}
                  </li>
                ))}
              </ul>
            </details>
          ))}
        </details>
      )}
      {(() => {
        const curated =
          lesson.summary_version === 2
            ? lesson.summary
            : undefined;
        const tasks =
          curated?.filter((item) => item.kind === "task") ?? [];
        const otherTasks = otherTaskNotes(
          lesson,
          curated ? tasks : undefined,
        ).map(({ asset, source }) => (
          <NoteItem
            key={noteKey(asset, source)}
            lesson={lesson}
            asset={asset}
            note={source}
            actions={actions}
          />
        ));
        return (
          <>
            <h3>作业与要求</h3>
            {tasks.map((item, index) => (
              <CuratedNote key={index} lesson={lesson} item={item} actions={actions} />
            ))}
            {otherTasks}
            {!tasks.length && !otherTasks.length && (
              <p>
                {lesson.assets.length > 0 &&
                lesson.assets.every(
                  (asset) =>
                    lesson.results[asset.id + "/notes"] != null,
                )
                  ? "已完成提取，未发现作业。"
                  : "作业尚未提取完成。"}
              </p>
            )}
            <div role="status">
              {copyStatus?.lesson === lesson.id &&
                copyStatus.message}
            </div>
            {!curated && lesson.summary && (
              <section>
                <h3>课堂速览</h3>
                {lesson.summary.map((item, index) => (
                  <CuratedNote
                    key={index}
                    lesson={lesson}
                    item={{ ...item, kind: "overview" }}
                    actions={actions}
                  />
                ))}
              </section>
            )}
            {curated?.some(
              (item) => item.kind === "overview",
            ) && (
              <section>
                <h3>课堂速览</h3>
                {curated
                  .filter((item) => item.kind === "overview")
                  .map((item, index) => (
                    <CuratedNote key={index} lesson={lesson} item={item} actions={actions} />
                  ))}
              </section>
            )}
            {curated &&
              [...studyTopics(curated)].map(([title, items]) => (
                <section key={title}>
                  <h3>{title}</h3>
                  {items.map((item, index) => (
                    <CuratedNote key={index} lesson={lesson} item={item} actions={actions} />
                  ))}
                </section>
              ))}
            {(curated ? ["uncertainty"] : reviewKinds).map(
              (kind) => {
                const cards = curated
                  ? curated
                      .filter((item) => item.kind === kind)
                      .map((item, index) => (
                        <CuratedNote key={index} lesson={lesson} item={item} actions={actions} />
                      ))
                  : lesson.assets.flatMap((asset) =>
                      notes(lesson, asset)
                        .filter((item) => item.kind === kind)
                        .map((item) => (
                          <NoteItem
                            key={noteKey(asset, item)}
                            lesson={lesson}
                            asset={asset}
                            note={item}
                            actions={actions}
                          />
                        )),
                    );
                return (
                  cards.length > 0 && (
                    <section key={kind}>
                      <h3>
                        {!curated && kind === "overview"
                          ? "分段要点"
                          : labels[kind]}
                      </h3>
                      {cards}
                    </section>
                  )
                );
              },
            )}
          </>
        );
      })()}
    </div>
  );
}
