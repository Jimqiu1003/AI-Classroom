import type { Asset, Lesson, LessonTab, Note, Row, Speaker, StudyNote } from "../types";
import { formatTime as stamp } from "../WorkspaceTools";

export const labels: Record<string, string> = {
  overview: "课堂速览",
  task: "要求与作业",
  knowledge: "知识点",
  vocabulary: "英语词汇",
  formula: "公式与代码",
  example: "例题与类比",
  mistake: "常见错误",
  review: "复习建议",
  uncertainty: "待核对",
};

export const reviewKinds = [
  "overview",
  "knowledge",
  "formula",
  "example",
  "mistake",
  "vocabulary",
  "review",
  "uncertainty",
];

export const lessonTabs: LessonTab[] = ["笔记", "转录", "资料"];

export function rows(l: Lesson, a: Asset): Row[] {
  return (
    (l.results[
      a.id + "/" + (a.kind === "audio" ? "asr" : "vision")
    ] as Row[]) || []
  );
}

export function reading(l: Lesson, a: Asset, i: number) {
  return (
    l.edits[a.id + "/row/" + i] ??
    ((l.results[a.id + "/cleanup"] as string[]) || [])[i] ??
    rows(l, a)[i]?.text ??
    ""
  );
}

export function notes(l: Lesson, a: Asset): Note[] {
  return (l.results[a.id + "/notes"] as Note[]) || [];
}

export function noteKey(a: Asset, n: Note) {
  return a.id + "/note/" + JSON.stringify([n.kind, n.source, n.text]);
}

export function studyTopics(items: StudyNote[]) {
  const themes = new Map<string, StudyNote[]>();
  for (const item of items) {
    if (!item.kind || ["overview", "task", "uncertainty"].includes(item.kind))
      continue;
    const title = item.topic || "本课复习要点";
    const group = themes.get(title) ?? [];
    group.push(item);
    themes.set(title, group);
  }
  return themes;
}

export function summarySources(lesson: Lesson, refs: string[]) {
  return refs.flatMap((ref) => {
    const separator = ref.indexOf("/");
    if (separator < 0) return [];
    const asset = lesson.assets.find(
      (item) => item.id === ref.slice(0, separator),
    );
    const source =
      asset && (lesson.summary_sources?.[asset.id] ?? notes(lesson, asset))[Number(ref.slice(separator + 1))];
    return asset && source ? [{ ref, asset, source }] : [];
  });
}

export function otherTaskNotes(lesson: Lesson, curated?: StudyNote[]) {
  const refs = (curated ?? []).flatMap((item) => item.sources);
  const covered = new Set(refs);
  const taskText = (asset: Asset, source: Note) =>
    (lesson.edits[noteKey(asset, source)] ?? source.text)
      .trim()
      .replace(/\s+/g, " ")
      .toLowerCase();
  const seen = new Set(
    summarySources(lesson, refs)
      .filter(({ source }) => source.kind === "task")
      .map(({ asset, source }) => taskText(asset, source)),
  );
  return lesson.assets.flatMap((asset) =>
    notes(lesson, asset).flatMap((source, index) => {
      const ref = asset.id + "/" + index;
      if (source.kind !== "task" || covered.has(ref)) return [];
      const key = noteKey(asset, source);
      const edited = key in lesson.edits || key + "/status" in lesson.edits;
      const text = taskText(asset, source);
      if (curated && seen.has(text) && !edited) return [];
      seen.add(text);
      return [{ asset, source, ref }];
    }),
  );
}

export function sourceLocation(row?: Row) {
  if (row?.page) return "第 " + row.page + " 页";
  return row?.start !== undefined ? stamp(row.start) : "待核对";
}

export const savedTab = (id: string): LessonTab => {
  const tab = localStorage.getItem("classroom.tab." + id);
  return lessonTabs.find((item) => item === tab) ?? "笔记";
};

export function speakerIds(l: Lesson, a: Asset, r: Row) {
  if (r.start == null || r.end == null) return [];
  return [
    ...new Set(
      ((l.results[a.id + "/speakers"] as Speaker[]) ?? [])
        .filter((s) => s.start < r.end! && s.end > r.start!)
        .map((s) => s.speaker),
    ),
  ].sort();
}

export function displaySpeaker(l: Lesson, a: Asset, i: number, ids: string[]) {
  const correction = l.edits[a.id + "/speaker-row/" + i];
  return (
    correction ??
    (ids.length
      ? ids.map((id) => l.edits[a.id + "/" + id] ?? id).join("、")
      : "说话人未知")
  );
}
