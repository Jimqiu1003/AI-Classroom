import type { Lesson, StudyNote } from "../types";
import {
  labels,
  noteKey,
  notes,
  otherTaskNotes,
  reading,
  rows,
  sourceLocation,
  studyTopics,
  summarySources,
} from "./lesson";
import { formatTime as stamp } from "../WorkspaceTools";

/** 导出为 Markdown，与原「导出笔记」按钮逐字一致。 */
export function notesMarkdown(l: Lesson) {
  const header = ["# " + l.course + " · " + l.title, l.date];
  function entry(item: StudyNote) {
    const refs = summarySources(l, item.sources).map(
      ({ asset, source }) =>
        asset.name + " · " + sourceLocation(rows(l, asset)[source.source]),
    );
    const label = labels[item.kind ?? "overview"] ?? "整课笔记";
    return (
      "- " +
      label +
      " · " +
      item.text +
      (refs.length ? " [来源 " + refs.join("；") + "]" : "")
    );
  }
  if (l.summary_version === 2 && l.summary) {
    const tasks = l.summary.filter((item) => item.kind === "task");
    const remainingTasks = otherTaskNotes(l, tasks).map(
      ({ asset, source, ref }) =>
        entry({
          kind: "task",
          text: l.edits[noteKey(asset, source)] ?? source.text,
          sources: [ref],
        }),
    );
    const overview = l.summary.filter((item) => item.kind === "overview");
    const uncertain = l.summary.filter((item) => item.kind === "uncertainty");
    return [
      ...header,
      "## 作业与要求",
      ...tasks.map(entry),
      ...remainingTasks,
      ...(overview.length ? ["## 课堂速览", ...overview.map(entry)] : []),
      ...[...studyTopics(l.summary)].flatMap(([title, items]) => [
        "## " + title,
        ...items.map(entry),
      ]),
      ...(uncertain.length ? ["## 待核对", ...uncertain.map(entry)] : []),
    ].join("\n\n");
  }
  return [
    ...header,
    ...(l.summary ?? []).map(entry),
    ...l.assets.flatMap((a) => [
      "## " + a.name,
      ...notes(l, a).map(
        (n) =>
          "- " +
          labels[n.kind] +
          " · " +
          (l.edits[noteKey(a, n)] ?? n.text) +
          " [来源 " +
          (n.source + 1) +
          "]",
      ),
      ...rows(l, a).map(
        (r, i) =>
          "[" +
          (i + 1) +
          "] " +
          (r.page ? "p." + r.page : stamp(r.start ?? 0)) +
          " " +
          reading(l, a, i),
      ),
    ]),
  ].join("\n\n");
}
