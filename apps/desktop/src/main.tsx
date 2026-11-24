import React, { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { Evidence } from "./Evidence";
import {
  formatTime as stamp,
  StatusDetails,
  WorkspacePanel,
} from "./WorkspaceTools";
import "./style.css";

type Asset = {
  id: string;
  name: string;
  path: string;
  kind: string;
  size: number;
};
type Row = {
  preview?: string;
  uncertain?: boolean;
  text: string;
  start?: number;
  end?: number;
  page?: number;
};
type Note = { kind: string; text: string; source: number };
type StudyNote = {
  text: string;
  sources: string[];
  kind?: string;
  topic?: string;
  schema_version?: number;
};
type Speaker = { start: number; end: number; speaker: string };
type NoteVersion = {
  summary: StudyNote[];
  version?: number | null;
  created_at?: string | null;
  sources: Record<string, Note[]>;
};
type Lesson = {
  summary?: StudyNote[];
  summary_version?: number;
  summary_dirty?: boolean;
  summary_created_at?: string;
  summary_sources?: Record<string, Note[]>;
  note_versions?: NoteVersion[];
  id: string;
  title: string;
  course: string;
  date: string;
  status: string;
  queued?: boolean;
  archived_at?: string | null;
  active_step?: string;
  assets: Asset[];
  results: Record<string, unknown>;
  edits: Record<string, string>;
};
type Catalog = {
  courses: string[];
  root: string;
  lessons: Lesson[];
  version?: string;
  storage?: { pending?: string; previous?: string; message?: string; overridden?: boolean };
};
const labels: Record<string, string> = {
  overview: "课堂速览",
  task: "要求与作业",
  instruction: "随堂要求",
  knowledge: "知识点",
  vocabulary: "英语词汇",
  formula: "公式与代码",
  example: "例题与类比",
  mistake: "常见错误",
  review: "复习建议",
  uncertainty: "待核对",
};
const navigationIcons: Record<string, string> = {
  首页: "\uE80F", 课程库: "\uE8F1", 作业: "\uE9D5",
  课堂: "\uE82D", 处理中心: "\uE823", 答疑: "\uE8BD",
};
function rows(l: Lesson, a: Asset): Row[] {
  return (
    (l.results[
      a.id + "/" + (a.kind === "audio" ? "asr" : "vision")
    ] as Row[]) || []
  );
}
function reading(l: Lesson, a: Asset, i: number) {
  return (
    l.edits[a.id + "/row/" + i] ??
    ((l.results[a.id + "/cleanup"] as string[]) || [])[i] ??
    rows(l, a)[i]?.text ??
    ""
  );
}
function notes(l: Lesson, a: Asset): Note[] {
  return (l.results[a.id + "/notes"] as Note[]) || [];
}
function noteKey(a: Asset, n: Note) {
  return a.id + "/note/" + JSON.stringify([n.kind, n.source, n.text]);
}
const reviewKinds = [
  "overview",
  "knowledge",
  "formula",
  "example",
  "mistake",
  "vocabulary",
  "review",
  "uncertainty",
];
function studyTopics(items: StudyNote[]) {
  const themes = new Map<string, StudyNote[]>();
  for (const item of items) {
    if (!item.kind || ["overview", "task", "instruction", "uncertainty"].includes(item.kind))
      continue;
    const title = item.topic || "本课复习要点";
    const group = themes.get(title) ?? [];
    group.push(item);
    themes.set(title, group);
  }
  return themes;
}
function summarySources(lesson: Lesson, refs: string[]) {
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
type AssignmentCategory = "homework" | "instruction" | "review";
const assignmentNames = {homework: "课后作业", instruction: "随堂要求", review: "待核对"};
type AssignmentSource = ReturnType<typeof summarySources>[number];

function classroomAssignments(lesson: Lesson) {
  const sources = lesson.assets.flatMap((asset) =>
    (lesson.summary_sources?.[asset.id] ?? notes(lesson, asset)).flatMap((source, index) =>
      ["task", "instruction"].includes(source.kind)
        ? [{ asset, source, ref: asset.id + "/" + index }]
        : [],
    ),
  );
  type Group = {text: string; category: AssignmentCategory; sources: AssignmentSource[]};
  const groups: Group[] = [];
  const normalize = (text: string) => text.trim().replace(/\s+/g, " ").toLowerCase();
  const used = new Set<string>();
  function add(group: Group) {
    const key = normalize(group.text);
    const existing = groups.find((item) => normalize(item.text) === key ||
      group.sources.some(({ref}) => item.sources.some((previous) => previous.ref === ref)));
    if (!existing) {
      groups.push(group);
      return;
    }
    if (existing.category !== group.category || normalize(existing.text) !== key) {
      if (normalize(existing.text) !== key && !existing.text.includes(group.text))
        existing.text += "\n另有一条可能冲突的要求：" + group.text;
      existing.category = "review";
    }
    for (const ref of group.sources) {
      if (!existing.sources.some((previous) => previous.ref === ref.ref)) existing.sources.push(ref);
    }
  }
  for (const item of lesson.summary ?? []) {
    if (item.kind !== "task" && item.kind !== "instruction") continue;
    const matched = summarySources(lesson, item.sources);
    const refs = matched.filter(({source}) => source.kind === "task" || source.kind === "instruction");
    if (!refs.length) continue;
    refs.forEach(({ref}) => used.add(ref));
    const edited = refs.length === 1 ? lesson.edits[noteKey(refs[0].asset, refs[0].source)] : undefined;
    add({text: edited ?? item.text, category: item.kind === "task" ? "homework" : "instruction", sources: refs});
  }
  for (const row of sources) {
    if (used.has(row.ref)) continue;
    const key = noteKey(row.asset, row.source);
    const text = lesson.edits[key] ?? row.source.text;
    const equivalent = groups.find((item) => normalize(item.text) === normalize(text) ||
      item.sources.some((entry) => normalize(lesson.edits[noteKey(entry.asset, entry.source)] ?? entry.source.text) === normalize(text)));
    if (equivalent) {
      if (!equivalent.sources.some(({ref}) => ref === row.ref)) equivalent.sources.push(row);
    } else {
      add({ text, category: row.source.kind === "instruction" ? "instruction" : "review", sources: [row] });
    }
  }
  return groups.map((group) => {
    const keys = group.sources.map(({asset, source}) => noteKey(asset, source)).sort();
    const statusKey = keys.find((key) => lesson.edits[key + "/assignment/status"] != null) ?? keys[0];
    const categoryKey = keys.find((key) => lesson.edits[key + "/category"] != null) ?? statusKey;
    const category = lesson.edits[categoryKey + "/category"] as AssignmentCategory | undefined;
    const oldStates = [...new Set(keys.map((key) => lesson.edits[key + "/status"]).filter(Boolean))];
    return {...group, statusKey, categoryKey,
      id: lesson.id + "/" + statusKey,
      category: category && Object.hasOwn(assignmentNames, category) ? category : group.category,
      status: lesson.edits[statusKey + "/assignment/status"] ?? (oldStates.length === 1 ? oldStates[0] : "待确认"),
    };
  });
}
function sourceLocation(row?: Row) {
  if (row?.page) return "第 " + row.page + " 页";
  return row?.start !== undefined ? stamp(row.start) : "待核对";
}
type LessonTab = "笔记" | "转录" | "资料";
const lessonTabs: LessonTab[] = ["笔记", "转录", "资料"];
const savedTab = (id: string): LessonTab => {
  const tab = localStorage.getItem("classroom.tab." + id);
  return lessonTabs.find((item) => item === tab) ?? "笔记";
};

const defaults = {
  DeepSeek: "deepseek-flash",
  OpenCode: "gpt-6-luna",
  "OpenCode Go": "deepseek-v4.1-flash",
  OpenAI: "gpt-4.1-mini",
};
type Provider = keyof typeof defaults;
type GoUsage = Record<
  string,
  { percent: number; status: string; resetsAt?: string }
>;
const providerLabel = (provider: Provider) =>
  provider === "OpenCode" ? "OpenCode Console" : provider;
const usageLabels: Record<string, string> = {
  rolling: "5 小时",
  weekly: "本周",
  monthly: "本月",
};

type ModelChecks = {
  modelDir: string;
  python: string;
  models: { name: string; status: string; detail: string }[];
  packages: Record<string, boolean>;
  ollama: boolean | null;
};

function App() {
  const saved = localStorage.getItem("classroom.provider");
  const [provider, setProvider] = useState<Provider>(
    saved && Object.hasOwn(defaults, saved) ? (saved as Provider) : "DeepSeek",
  );
  const [model, setModel] = useState(
    localStorage.getItem("classroom.model." + provider) ?? defaults[provider],
  );
  const [cloudLessons, setCloudLessons] = useState(
    localStorage.getItem("classroom.cloudLessons") === "true",
  );
  const [apiStatus, setApiStatus] = useState("");
  const [keyStatus, setKeyStatus] = useState("");
  const [goUsage, setGoUsage] = useState<GoUsage | null>(null);
  const [goProtocol, setGoProtocol] = useState(
    localStorage.getItem("classroom.goProtocol") ?? "",
  );
  const [reuseConsole, setReuseConsole] = useState(
    localStorage.getItem("classroom.goReuseConsole") === "true",
  );
  const tutorSession = React.useRef(crypto.randomUUID());
  const route = {
    provider,
    model: model.trim(),
    protocol: provider === "OpenCode Go" && goProtocol ? goProtocol : undefined,
    reuse_console: provider === "OpenCode Go" && reuseConsole,
  };
  useEffect(() => {
    let active = true;
    setKeyStatus("");
    invoke<string>("cloud_key_status", { provider })
      .then((status) => {
        if (active) setKeyStatus(status);
      })
      .catch(() => {
        if (active) setKeyStatus("unavailable");
      });
    return () => {
      active = false;
    };
  }, [provider]);

  const [data, setData] = useState<Catalog>({
      root: "",
      lessons: [],
      courses: [],
    }),
    [selected, select] = useState(
      localStorage.getItem("classroom.recent") ?? "",
    ),
    [view, setView] = useState("首页"),
    [filter, setFilter] = useState("");
  const [course, setCourse] = useState("AP Calculus"),
    [title, setTitle] = useState(""),
    [date, setDate] = useState(new Date().toLocaleDateString("sv-SE"));
  const [error, setError] = useState(""),
    [busy, setBusy] = useState(false),
    [context, setContext] = useState(""),
    [question, setQuestion] = useState(""),
    [answer, setAnswer] = useState(""),
    [cloud, setCloud] = useState(cloudLessons);
  const [copyStatus, setCopyStatus] = useState<{
    lesson: string;
    message: string;
  } | null>(null);
  const [pending, setPending] = useState<string[]>([]),
    [checks, setChecks] = useState<ModelChecks | null>(null),
    [secret, setSecret] = useState("");
  const [attachment, setAttachment] = useState<{
    ref: [string, string, number];
    preview: string;
  } | null>(null);
  const [tab, setTab] = useState<LessonTab>(() => savedTab(selected));
  const [archived, setArchived] = useState(false);
  const [assignmentFilter, setAssignmentFilter] = useState("homework");
  const [assignmentProgress, setAssignmentProgress] = useState("all");
  const [assignmentFeedback, setAssignmentFeedback] = useState("");
  const [includeArchivedAssignments, setIncludeArchivedAssignments] = useState(false);
  const [readVersion, setReadVersion] = useState(-1);
  const [statusFilter, setStatusFilter] = useState("全部");
  const [ascending, setAscending] = useState(false);
  const [audioId, setAudioId] = useState("");
  const [audioOpen, setAudioOpen] = useState(false);
  const [playhead, setPlayhead] = useState(0);
  const [search, setSearch] = useState("");
  const [follow, setFollow] = useState(false);
  const [original, setOriginal] = useState(false);
  const [editing, setEditing] = useState<{ key: string; value: string } | null>(
    null,
  );
  const [source, setSource] = useState<{ asset: string; row: number } | null>(
    null,
  );
  const [panel, setPanel] = useState<"来源" | "答疑" | null>(null);
  const [pinned, setPinned] = useState(false);
  const panelLauncher = React.useRef<HTMLElement | null>(null);
  const editLauncher = React.useRef<HTMLElement | null>(null);
  const pageHeading = React.useRef<HTMLHeadingElement>(null);
  const player = React.useRef<HTMLAudioElement>(null);
  const pendingSeek = React.useRef<{
    asset: string;
    time: number;
    play: boolean;
  } | null>(null);
  const mainArea = React.useRef<HTMLElement>(null);
  const navigationFocus = React.useRef(false);
  const [tutorPending, setTutorPending] = useState(false);
  const [tutorError, setTutorError] = useState("");
  const tutorRequest = React.useRef(0);
  const [signal, setSignal] = useState<{
    lesson: string;
    asset: string;
    covered: number;
    duration: number;
  } | null>(null);
  const [theme, setTheme] = useState(
    localStorage.getItem("classroom.theme") ?? "system",
  );
  const [font, setFont] = useState(
    Number(localStorage.getItem("classroom.font")) || 16,
  );
  const [compact, setCompact] = useState(
    matchMedia("(max-width: 1080px)").matches,
  );
  const [localOffer, setLocalOffer] = useState("");
  useEffect(() => {
    const query = matchMedia("(max-width: 1080px)");
    const resize = () => setCompact(query.matches);
    query.addEventListener("change", resize);
    return () => query.removeEventListener("change", resize);
  }, []);
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  const lastRevision = React.useRef(-1);
  const [storageCandidate, setStorageCandidate] = useState<{path: string; kind: "existing" | "empty"} | null>(null);
  const [storageError, setStorageError] = useState("");
  const [catalogLoaded, setCatalogLoaded] = useState(false);
  const [checkVersion, setCheckVersion] = useState(0);
  const [checkError, setCheckError] = useState("");
  useEffect(() => {
    if (view !== "设置") return;
    let active = true;
    setChecks(null);
    setCheckError("");
    invoke<ModelChecks>("diagnostics", { cloud: cloudLessons }).then(
      (value) => {
        if (active) setChecks(value);
      },
      (error) => {
        if (active) setCheckError(String(error));
      },
    );
    return () => {
      active = false;
    };
  }, [view, cloudLessons, checkVersion]);
  const activeLessons = data.lessons.filter((l) => !l.archived_at);
  const recent = activeLessons.find(
    (l) => l.id === localStorage.getItem("classroom.recent"),
  );
  const lesson =
    data.lessons.find((l) => l.id === selected) ?? activeLessons[0];
  const audios = lesson?.assets.filter((a) => a.kind === "audio") ?? [];
  const audio = audios.find((a) => a.id === audioId) ?? audios[0];
  const returnView = React.useRef("课程库");
  const scrollKey =
    view === "课堂" && lesson ? `lesson.${lesson.id}.${tab}` : view;
  const positions = React.useRef<Record<string, number>>({});
  const running = activeLessons.filter((l) => l.queued);
  const waiting = activeLessons.filter((l) => !l.queued && l.status !== "完成");
  const finished = activeLessons.filter(
    (l) => !l.queued && l.status === "完成",
  );
  const library = data.lessons
    .filter((l) => Boolean(l.archived_at) === archived)
    .filter((l) =>
      `${l.course} ${l.title} ${l.date}`
        .toLowerCase()
        .includes(filter.trim().toLowerCase()),
    )
    .filter(
      (l) =>
        statusFilter === "全部" ||
        (statusFilter === "处理中"
          ? l.queued
          : statusFilter === "完成"
            ? !l.queued && l.status === "完成"
            : statusFilter === "失败"
              ? l.status?.startsWith("处理暂停")
              : !l.queued &&
                l.status !== "完成" &&
                !l.status?.startsWith("处理暂停")),
    )
    .sort((a, b) => (ascending ? 1 : -1) * a.date.localeCompare(b.date));
  const focusedRow = audio
    ? rows(lesson!, audio).findIndex(
        (r) =>
          r.start !== undefined &&
          playhead >= r.start &&
          playhead < (r.end ?? r.start),
      )
    : -1;
  React.useLayoutEffect(() => {
    const area = mainArea.current;
    if (area)
      area.scrollTop =
        positions.current[scrollKey] ??
        (view === "课堂"
          ? Number(localStorage.getItem("classroom.scroll." + scrollKey)) || 0
          : 0);
  }, [scrollKey]);
  useEffect(() => {
    if (view !== "课堂" || !lesson) return;
    if (!lesson.archived_at)
      localStorage.setItem("classroom.recent", lesson.id);
    localStorage.setItem("classroom.tab." + lesson.id, tab);
  }, [view, lesson?.id, lesson?.archived_at, tab]);
  useEffect(() => {
    if (
      !follow ||
      view !== "课堂" ||
      tab !== "转录" ||
      !audio ||
      focusedRow < 0
    )
      return;
    document
      .getElementById(audio.id + "-" + focusedRow)
      ?.scrollIntoView({ block: "nearest" });
  }, [follow, view, tab, audio?.id, focusedRow]);
  useEffect(() => {
    if (!running.length) {
      setSignal(null);
      return;
    }
    let active = true;
    const poll = () =>
      invoke<typeof signal>("processing_audio")
        .then((s) => {
          if (active) setSignal(s);
        })
        .catch(() => {});
    poll();
    const timer = setInterval(poll, 850);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, [running.length]);

  function navigate(next: string) {
    if (editing && !confirm("放弃尚未保存的转录修订？")) return;
    if (editing) setEditing(null);
    if (next !== view) navigationFocus.current = true;
    if (next !== view) {
      tutorRequest.current++;
      setTutorPending(false);
      setTutorError("");
    }
    if (next !== "课堂") {
      setPanel(null);
      setSource(null);
      player.current?.pause();
    }
    if (next === "答疑") {
      setContext("");
      setAttachment(null);
      setAnswer("");
    }
    setView(next);
  }

  React.useLayoutEffect(() => {
    if (!navigationFocus.current) return;
    navigationFocus.current = false;
    const heading = mainArea.current?.querySelector<HTMLElement>("h2");
    if (heading) heading.tabIndex = -1;
    (heading ?? mainArea.current)?.focus({preventScroll: true});
  }, [view, lesson?.id]);

  function seekReady(asset: string) {
    const next = pendingSeek.current;
    const element = player.current;
    if (!next || next.asset !== asset || !element || !element.readyState)
      return;
    element.currentTime = next.time;
    pendingSeek.current = null;
    if (next.play) element.play().catch((e) => setError(String(e)));
  }

  function jump(asset: Asset, time: number, play = true) {
    setAudioOpen(true);
    pendingSeek.current = { asset: asset.id, time, play };
    setAudioId(asset.id);
    if (audio?.id === asset.id) seekReady(asset.id);
  }

  function closePanel() {
    setPanel(null);
    requestAnimationFrame(() => {
      if (panelLauncher.current?.isConnected) panelLauncher.current.focus();
      if (document.activeElement !== panelLauncher.current) pageHeading.current?.focus();
    });
  }

  function beginEditing(key: string, value: string, trigger: HTMLElement) {
    editLauncher.current = trigger;
    setEditing({ key, value });
  }

  function closeEditor() {
    setEditing(null);
    requestAnimationFrame(() => {
      if (editLauncher.current?.isConnected) editLauncher.current.focus();
      else pageHeading.current?.focus();
    });
  }

  function showSource(l: Lesson, a: Asset, index: number, play = false) {
    const row = rows(l, a)[index];
    if (l.id !== lesson?.id || view !== "课堂") pick(l);
    if (!panel)
      panelLauncher.current = document.activeElement as HTMLElement | null;
    setSource({ asset: a.id, row: index });
    setPanel("来源");
    if (play && row?.start !== undefined && a.kind === "audio") jump(a, row.start);
  }

  async function queueLesson(l: Pick<Lesson, "id" | "assets">, local = false) {
    const useCloud = cloudLessons && !local;
    if (
      useCloud &&
      !confirm(
        "授权 " +
          providerLabel(provider) +
          " / " +
          model +
          " 处理本节课的转录、提取结果、课件文字和渲染页面？原始音频保留在本机。\n" +
          l.assets.map((a) => a.name).join("\n"),
      )
    ) {
      setLocalOffer(l.id);
      return;
    }
    await invoke("enqueue", {
      id: l.id,
      route: useCloud ? route : null,
      assets: l.assets.map((a) => a.id),
    });
    setLocalOffer("");
  }

  async function refresh() {
    setPending(await invoke<string[]>("dropped_files"));
    const v = await invoke<number>("revision");
    if (v !== lastRevision.current) {
      setData(await invoke<Catalog>("catalog"));
      setCatalogLoaded(true);
      lastRevision.current = v;
    }
  }
  useEffect(() => {
    refresh().catch((e) => setError(String(e)));
    const timer = setInterval(
      () => refresh().catch((e) => setError(String(e))),
      4000,
    );
    return () => clearInterval(timer);
  }, []);
  async function action(fn: () => Promise<unknown>) {
    setBusy(true);
    setError("");
    try {
      await fn();
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  async function storageAction(fn: () => Promise<unknown>) {
    setStorageError("");
    setBusy(true);
    try {
      await fn();
      setData(await invoke<Catalog>("catalog"));
    } catch (e) {
      setStorageError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function checkStorage(path?: string) {
    setStorageCandidate(null);
    const candidate = path ?? await invoke<string | null>("choose_data");
    if (candidate) setStorageCandidate(await invoke("inspect_data", { path: candidate }));
  }
  function edit(l: Lesson, key: string, value: string) {
    return invoke("revise", { id: l.id, key, value });
  }
  function pick(l: Lesson) {
    if (view !== "课堂") returnView.current = view;
    if (l.id !== selected) {
      tutorRequest.current++;
      setTutorPending(false);
      setTutorError("");
      navigationFocus.current = true;
      setAudioId("");
      setAudioOpen(false);
      setReadVersion(-1);
      setPlayhead(0);
      setTab(savedTab(l.id));
      setOriginal(false);
      setSearch("");
      setEditing(null);
      setPanel(null);
      setSource(null);
    }
    select(l.id);
    if (view !== "课堂") navigationFocus.current = true;
    setView("课堂");
    setContext("");
    setAttachment(null);
    setAnswer("");
  }
  function ask(text: string, image: typeof attachment = null, draft = "") {
    tutorRequest.current++;
    setTutorPending(false);
    setTutorError("");
    setAttachment(image);
    setQuestion(draft);
    setContext(text);
    setAnswer("");
    setCloud(cloudLessons);
    if (view === "课堂") {
      if (!panel)
        panelLauncher.current = document.activeElement as HTMLElement | null;
      setPanel("答疑");
    } else {
      setView("答疑");
    }
  }
  function studyActions(
    l: Lesson,
    text: string,
    sources: { asset: Asset; source: Note }[],
  ) {
    const excerpt = [
      "知识点：" + text.slice(0, 1600),
      ...sources
        .slice(0, 2)
        .map(({ asset, source }) => {
          const row = rows(l, asset)[source.source];
          const excerpt = reading(l, asset, source.source).slice(0, 500);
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
        setCopyStatus({
          lesson: l.id,
          message: "已复制精选上下文，可粘贴到 GPT。",
        });
      } catch {
        ask(excerpt, null, prompt);
        setCopyStatus({
          lesson: l.id,
          message: "剪贴板不可用，请在答疑面板手动复制材料。",
        });
      }
    }
    return (
      <div className="inline-actions">
        <button className="primary" onClick={() => ask(excerpt, null, prompt)}>
          让 AI 再讲一遍
        </button>
        <button
          onClick={() =>
            ask(excerpt, null, "请给一个例子，并逐步说明它如何应用这个知识点。")
          }
        >
          举个例子
        </button>
        <button
          onClick={() =>
            ask(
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
  function curatedNote(l: Lesson, item: StudyNote, index: number) {
    const sources = summarySources(l, item.sources);
    return (
      <article className="study-note" key={index}>
        {item.kind &&
          !["overview", "task", "uncertainty"].includes(item.kind) && (
            <strong>{labels[item.kind]}</strong>
          )}
        <p className="study-note-text">{item.text}</p>
        {item.kind !== "overview" &&
          item.kind !== "task" &&
          item.kind !== "uncertainty" &&
          studyActions(l, item.text, sources)}
        {sources.length > 0 ? (
          <details>
            <summary>查看来源</summary>
            <div className="inline-actions">
              {sources.map(({ ref, asset, source }) => (
                <button
                  key={ref}
                  onClick={() => showSource(l, asset, source.source)}
                >
                  来源 · {asset.name}{" "}
                  {sourceLocation(rows(l, asset)[source.source])}
                </button>
              ))}
            </div>
            {sources.map(({ ref, asset, source }) => {
              if (source.kind === "task" && item.kind === "task")
                return note(l, asset, source, false);
              const key = noteKey(asset, source);
              const text = l.edits[key] ?? source.text;
              return (
                <button
                  key={ref + "/revise"}
                  onClick={() => {
                    const next = prompt("修订来源笔记", text);
                    if (next) action(() => edit(l, key, next));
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
  function note(l: Lesson, a: Asset, n: Note, showEvidence = true) {
    const key = noteKey(a, n),
      text = l.edits[key] ?? n.text,
      r = rows(l, a)[n.source];
    return (
      <article id={a.id + "-note-" + notes(l, a).indexOf(n)} key={key}>
        <strong>{labels[n.kind]}</strong>
        <p>{text}</p>
        {n.kind !== "task" &&
          n.kind !== "uncertainty" &&
          studyActions(l, text, [{ asset: a, source: n }])}
        {showEvidence && (
          <button onClick={() => showSource(l, a, n.source)}>
            来源 · {a.name} {sourceLocation(r)}
          </button>
        )}
        <button
          onClick={() => {
            let v = prompt("修订内容", text);
            if (v) action(() => edit(l, key, v));
          }}
        >
          修订
        </button>
        {n.kind === "task" && (
          <select
            aria-label="任务状态"
            value={l.edits[key + "/status"] ?? "待确认"}
            onChange={(e) =>
              action(() => edit(l, key + "/status", e.target.value))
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
  function assignmentCard(l: Lesson, item: ReturnType<typeof classroomAssignments>[number]) {
    const label = item.text.slice(0, 48);
    return (
      <article className="assignment-row" key={item.id}>
        <div className="assignment-content">
          <small>{assignmentNames[item.category]}</small>
          <p>{item.text}</p>
          <details>
            <summary>查看来源</summary>
            <div className="inline-actions">
              {item.sources.map(({ref, asset, source}) => (
                <button key={ref} onClick={() => showSource(l, asset, source.source)}>
                  来源 · {asset.name} {sourceLocation(rows(l, asset)[source.source])}
                </button>
              ))}
              <button onClick={() => { pick(l); ask(item.text); }}>就此提问</button>
              <button onClick={() => {
                const next = prompt("修订作业内容", item.text);
                if (next?.trim()) action(() => edit(l, item.statusKey, next.trim()));
              }}>修订</button>
            </div>
          </details>
        </div>
        <div className="assignment-fields">
          <select aria-label={`分类 · ${label}`} value={item.category} disabled={busy || l.queued}
            onChange={(event) => {
              const value = event.target.value;
              setAssignmentFeedback("");
              action(async () => {
                await edit(l, item.categoryKey + "/category", value);
                setAssignmentFeedback("作业分类已保存。");
              });
            }}>
            {Object.entries(assignmentNames).map(([key, name]) => <option value={key} key={key}>{name}</option>)}
          </select>
          <select aria-label={`任务状态 · ${label}`} value={item.status} disabled={busy || l.queued}
            onChange={(event) => {
              const value = event.target.value;
              setAssignmentFeedback("");
              action(async () => {
                await edit(l, item.statusKey + "/assignment/status", value);
                setAssignmentFeedback("作业状态已保存。");
              });
            }}>
            {["待确认", "已确认", "已完成"].map((status) => <option key={status}>{status}</option>)}
          </select>
        </div>
      </article>
    );
  }

  function markdown(l: Lesson) {
    const header = ["# " + l.course + " · " + l.title, l.date];
    const tasks = classroomAssignments(l).map((item) =>
      "- " + assignmentNames[item.category] + " · " + item.text + " · " + item.status +
      " [来源 " + item.sources.map(({asset, source}) => asset.name + " · " + sourceLocation(rows(l, asset)[source.source])).join("；") + "]",
    );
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
      const overview = l.summary.filter((item) => item.kind === "overview");
      const uncertain = l.summary.filter((item) => item.kind === "uncertainty");
      return [
        ...header,
        "## 作业与要求",
        ...tasks,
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
      ...(tasks.length ? ["## 作业与要求", ...tasks] : []),
      ...(l.summary ?? []).map(entry),
      ...l.assets.flatMap((a) => [
        "## " + a.name,
        ...notes(l, a).filter((n) => n.kind !== "task" && n.kind !== "instruction").map(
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
  const tutorForm = (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (tutorPending) return;
        void (async () => {
          if (
            cloud &&
            !confirm(
              "授权向 " +
                providerLabel(provider) +
                " / " +
                model +
                " 发送当前显示的材料、附图和问题？",
            )
          )
            return;
          const request = ++tutorRequest.current;
          setTutorPending(true);
          setTutorError("");
          try {
            const result = await invoke<string>("tutor", {
              context,
              question,
              cloud,
              route: cloud ? { ...route, session: tutorSession.current } : null,
              attachment: attachment?.ref ?? null,
            });
            if (tutorRequest.current === request) setAnswer(result);
          } catch (error) {
            if (tutorRequest.current === request) setTutorError(String(error));
          } finally {
            if (tutorRequest.current === request) setTutorPending(false);
          }
        })();
      }}
    >
      {view === "答疑" && <h2>课堂答疑</h2>}
      {attachment && (
        <figure>
          <img
            src={convertFileSrc(attachment.preview)}
            style={{ maxWidth: "100%", maxHeight: 340 }}
            alt="本次提问将发送的课堂页面"
          />
          <figcaption>
            本次提问附带此页{" "}
            <button type="button" onClick={() => setAttachment(null)}>
              移除
            </button>
          </figcaption>
        </figure>
      )}
      <label>
        本次使用的课堂材料
        <textarea
          value={context}
          onChange={(e) => setContext(e.target.value)}
        />
      </label>
      <label>
        问题
        <textarea
          required
          value={question}
          onChange={(e) => setQuestion(e.target.value)}
        />
      </label>
      <label>
        <input
          type="checkbox"
          checked={cloud}
          onChange={(e) => setCloud(e.target.checked)}
        />{" "}
        使用云端 {provider} · {model}
      </label>
      <button className="primary" disabled={tutorPending}>{tutorPending ? "正在回答…" : "提问"}</button>
      <div role="alert">{tutorError}</div>
      <p role="status">{tutorPending ? "正在生成补充讲解。" : answer ? "补充讲解已就绪。" : ""}</p>
      <div>
        {answer && (
          <>
            <h3>AI 补充讲解</h3>
            <p className="study-note-text">{answer}</p>
          </>
        )}
      </div>
      {answer && (
        <button
          type="button"
          onClick={() => {
            setContext(
              context + "\n上一轮问题：" + question + "\nAI 补充：" + answer,
            );
            setQuestion("");
            setAnswer("");
            setCloud(cloudLessons);
          }}
        >
          继续追问
        </button>
      )}
    </form>
  );

  function setArchivedState(l: Lesson) {
    action(() =>
      invoke("archive_lesson", { id: l.id, archive: !l.archived_at }),
    );
  }

  function lessonTools(l: Lesson, inDetail = false) {
    const studyReady = l.status === "完成" && !l.summary_dirty;
    return (
      <details className="lesson-tools">
        <summary>更多操作</summary>
        <div className="inline-actions">
          <button
            onClick={() => {
              const title = prompt("课堂标题", l.title);
              if (title)
                action(() => invoke("rename_lesson", { id: l.id, title }));
            }}
          >
            重命名
          </button>
          {inDetail && studyReady && !l.archived_at && <>
            <button disabled={busy || l.queued} onClick={() => action(() => queueLesson(l))}>处理课堂</button>
            <button disabled={busy || l.queued} onClick={() => action(() => invoke("import_lesson", { ...l }))}>
              补充资料
            </button>
          </>}
          <button
            onClick={() =>
              action(() => invoke("export_text", { text: markdown(l) }))
            }
          >
            导出笔记
          </button>
          <button
            onClick={() =>
              action(() =>
                invoke("export_text", {
                  text: l.assets
                    .filter((a) => a.kind === "audio")
                    .flatMap((a) => [
                      a.name,
                      ...rows(l, a).map(
                        (r, i) => stamp(r.start ?? 0) + " " + reading(l, a, i),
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
            disabled={busy || l.queued}
            onClick={() => setArchivedState(l)}
          >
            {l.archived_at ? "恢复课堂" : "归档课堂"}
          </button>
          {l.queued && <small>等待处理结束后可归档</small>}
          <button
            className="danger"
            disabled={busy || l.queued}
            onClick={() => {
              if (confirm("删除本节课堂的导入副本、修订、笔记与任务？"))
                action(() => invoke("delete_lesson", { id: l.id }));
            }}
          >
            删除课堂
          </button>
        </div>
      </details>
    );
  }

  function lessonItem(l: Lesson, tools = false) {
    return (
      <article className="library-row" key={l.id}>
        <div>
          <button className="link-button" onClick={() => pick(l)}>
            {l.title}
          </button>
          <small>
            {l.course} · {l.date}
          </small>
        </div>
        <span className="status-label">{l.status ?? "待处理"}</span>
        {tools && lessonTools(l)}
      </article>
    );
  }

  function speakerIds(l: Lesson, a: Asset, r: Row) {
    if (r.start == null || r.end == null) return [];
    return [
      ...new Set(
        ((l.results[a.id + "/speakers"] as Speaker[]) ?? [])
          .filter((s) => s.start < r.end! && s.end > r.start!)
          .map((s) => s.speaker),
      ),
    ].sort();
  }

  function displaySpeaker(l: Lesson, a: Asset, i: number, ids: string[]) {
    const correction = l.edits[a.id + "/speaker-row/" + i];
    return (
      correction ??
      (ids.length
        ? ids.map((id) => l.edits[a.id + "/" + id] ?? id).join("、")
        : "说话人未知")
    );
  }

  function transcript(l: Lesson, a: Asset) {
    const entries = rows(l, a);
    const visible = entries.flatMap((r, i) => {
      const text = original ? r.text : reading(l, a, i);
      const ids = speakerIds(l, a, r);
      return !search.trim() ||
        text.toLowerCase().includes(search.trim().toLowerCase())
        ? [{ r, i, text, ids, speaker: displaySpeaker(l, a, i, ids) }]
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
                      id={a.id + "-" + entry.i}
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
                  const key = a.id + "/row/" + i;
                  const alternative = (
                    l.results[a.id + "/verify"] as
                      { alternatives?: Record<number, string> } | undefined
                  )?.alternatives?.[i];
                  return (
                    <div key={i} className="segment-controls">
                      <div className="inline-actions">
                        <button
                          className="timestamp"
                          disabled={r.start == null}
                          onClick={() => showSource(l, a, i)}
                        >
                          {r.start == null ? "时间缺失" : stamp(r.start)}
                        </button>
                        <button
                          disabled={busy || l.queued}
                          onClick={(event) =>
                            beginEditing(
                              key,
                              reading(l, a, i),
                              event.currentTarget,
                            )
                          }
                        >
                          修订转录
                        </button>
                        <button onClick={() => ask(reading(l, a, i))}>
                          就此提问
                        </button>
                        <button
                          disabled={busy || l.queued}
                          onClick={(event) => {
                            const trigger = event.currentTarget;
                            action(async () => {
                              const value = await invoke<string>(
                                "review_segment",
                                { id: l.id, aid: a.id, index: i },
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
                            disabled={busy || l.queued}
                            onClick={() => {
                              const value = prompt(
                                "确认说话人",
                                l.edits[a.id + "/" + id] ?? id,
                              );
                              if (value)
                                action(() => edit(l, a.id + "/" + id, value));
                            }}
                          >
                            {l.edits[a.id + "/" + id] ?? id}
                          </button>
                        ))}
                        <button
                          disabled={busy || l.queued}
                          onClick={() => {
                            const speakerKey = a.id + "/speaker-row/" + i;
                            const value = prompt(
                              "此片段说话人",
                              l.edits[speakerKey] ?? "",
                            );
                            if (value) action(() => edit(l, speakerKey, value));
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
                              action(async () => {
                                await edit(l, key, value);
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

  const sourceAsset = lesson?.assets.find((a) => a.id === source?.asset);
  const sourceRow =
    sourceAsset && lesson && source
      ? rows(lesson, sourceAsset)[source.row]
      : undefined;

  return (
    <div className="app-shell">
      <a className="skip-link" href="#current-page" onClick={(event) => {
        event.preventDefault();
        mainArea.current?.focus();
      }}>跳到当前页面</a>
      <aside className="app-sidebar">
        <h1><span className="app-mark" aria-hidden="true" />课堂学习伴侣</h1>
        <button
          className="primary import-button"
          aria-current={view === "导入" ? "page" : undefined}
          onClick={() => navigate("导入")}
        >
          导入课堂
        </button>
        <nav aria-label="应用导航">
          {["首页", "课程库", "作业", "课堂", "处理中心", "答疑"].map((v) => (
            <button
              key={v}
              data-page={v}
              aria-label={v}
              aria-current={v === view ? "page" : undefined}
              onClick={() => navigate(v)}
            >
              <span className="nav-icon" aria-hidden="true">{navigationIcons[v]}</span>
              {v}
              {v === "处理中心" && running.length > 0
                ? " · " + running.length
                : ""}
            </button>
          ))}
        </nav>
        <button
          className="settings-entry"
          aria-current={view === "设置" ? "page" : undefined}
          onClick={() => navigate("设置")}
        >
          设置
        </button>
      </aside>
      <main
        className="app-main"
        id="current-page"
        tabIndex={-1}
        ref={mainArea}
        aria-label="当前页面"
        onScroll={(e) => {
          const top = e.currentTarget.scrollTop;
          positions.current[scrollKey] = top;
          if (view === "课堂")
            localStorage.setItem("classroom.scroll." + scrollKey, String(top));
        }}
      >
        <div role="alert">{error}</div>
        {view === "首页" && (
          <>
            <h2>{!catalogLoaded || activeLessons.length ? "学习首页" : "开始第一节课堂"}</h2>
            {data.storage?.message && <div className="inline-actions">
              <p role="status">{data.storage.message}</p>
              <button className="link-button" onClick={() => navigate("设置")}>查看存储设置</button>
            </div>}
            {!catalogLoaded && !error && <p role="status">正在读取课堂库…</p>}
            {catalogLoaded && !activeLessons.length && (
              <>
                <p>选一段录音，可同时导入课件或板书。</p>
                <button className="primary" onClick={() => navigate("导入")}>
                  导入课堂
                </button>
              </>
            )}
            {recent && (
              <div className="continue-study">
                <h3>继续学习</h3>
                <p>{recent.title}</p>
                <small>
                  {recent.course} · {recent.date}
                </small>
                <button className="primary" onClick={() => pick(recent)}>
                  继续{savedTab(recent.id)}
                </button>
              </div>
            )}
            {running.length > 0 && (
              <>
                <h3>正在处理</h3>
                {running.map((l) => lessonItem(l))}
              </>
            )}
            {activeLessons.length > 0 && (
              <>
                <h3>最近课堂</h3>
                {activeLessons.slice(0, 6).map((l) => lessonItem(l))}
              </>
            )}
          </>
        )}
        {view === "课程库" && (
          <>
            <h2>课程库</h2>
            <div className="inline-actions library-filters">
              <label>
                查找课堂
                <input
                  type="search"
                  value={filter}
                  onChange={(e) => setFilter(e.target.value)}
                  placeholder="搜索课程、标题或日期"
                />
              </label>
              <label>
                处理状态
                <select
                  value={statusFilter}
                  onChange={(e) => setStatusFilter(e.target.value)}
                >
                  {["全部", "待处理", "处理中", "完成", "失败"].map((v) => (
                    <option key={v}>{v}</option>
                  ))}
                </select>
              </label>
              <label>
                日期排序
                <select
                  value={ascending ? "old" : "new"}
                  onChange={(e) => setAscending(e.target.value === "old")}
                >
                  <option value="new">最新在前</option>
                  <option value="old">最早在前</option>
                </select>
              </label>
            </div>
            <div className="inline-actions">
              <button
                aria-pressed={!archived}
                onClick={() => setArchived(false)}
              >
                日常课堂
              </button>
              <button aria-pressed={archived} onClick={() => setArchived(true)}>
                已归档
              </button>
              <button
                onClick={() => {
                  const name = prompt("课程名称");
                  if (name) action(() => invoke("create_course", { name }));
                }}
              >
                新建课程
              </button>
            </div>
            {!library.length && (
              <p>
                {archived ? "没有符合条件的归档课堂。" : "没有符合条件的课堂。"}
              </p>
            )}
            {[...new Set(library.map((l) => l.course))].map((courseName) => (
              <div key={courseName}>
                <h3>{courseName}</h3>
                {library
                  .filter((l) => l.course === courseName)
                  .map((l) => lessonItem(l, true))}
              </div>
            ))}
            {!archived &&
              !filter.trim() &&
              statusFilter === "全部" &&
              data.courses
                .filter((name) => !data.lessons.some((l) => l.course === name))
                .map((name) => <p key={name}>{name} · 尚无课堂</p>)}
          </>
        )}
        {view === "处理中心" && (
          <>
            <h2>处理中心</h2>
            {[
              ["排队与运行", running],
              ["需处理", waiting],
              ["最近完成", finished.slice(0, 10)],
            ].map(([label, list]) => (
              <div key={label as string}>
                <h3>{label as string}</h3>
                {!(list as Lesson[]).length && <p>暂无课堂</p>}
                {(list as Lesson[]).map((l) => (
                  <div key={l.id}>
                    {lessonItem(l)}
                    <StatusDetails lesson={l} signal={signal} />
                    {!l.queued && l.status !== "完成" && (
                      <button
                        disabled={busy}
                        onClick={() => action(() => queueLesson(l))}
                      >
                        {l.status?.startsWith("处理暂停")
                          ? "重试处理"
                          : "处理课堂"}
                      </button>
                    )}
                    {localOffer === l.id && (
                      <button
                        disabled={busy}
                        onClick={() => action(() => queueLesson(l, true))}
                      >
                        改为本地处理
                      </button>
                    )}
                  </div>
                ))}
              </div>
            ))}
          </>
        )}
        {view === "导入" && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              action(async () => {
                const process =
                  (e.nativeEvent as SubmitEvent).submitter?.getAttribute(
                    "value",
                  ) === "process";
                const imported = await invoke<string | null>("import_lesson", {
                  id: null,
                  course,
                  title,
                  date,
                });
                if (imported) {
                  const snapshot = await invoke<Catalog>("catalog");
                  const saved = snapshot.lessons.find((l) => l.id === imported);
                  setData(snapshot);
                  if (saved) pick(saved);
                  setTitle("");
                  if (process && saved) await queueLesson(saved);
                }
              });
            }}
          >
            <h2>导入一节课</h2>
            <p>
              {pending.length
                ? "已拖入：" + pending.join("、")
                : "可将录音和课件拖入窗口，或使用文件选择器。"}
            </p>
            <label>
              课程
              <input
                list="courses"
                required
                value={course}
                onChange={(e) => setCourse(e.target.value)}
              />
            </label>
            <datalist id="courses">
              {[
                ...new Set([
                  ...data.courses,
                  "AP Calculus",
                  "English 11",
                  "AP Computer Science A",
                ]),
              ].map((s) => (
                <option key={s}>{s}</option>
              ))}
            </datalist>
            <label>
              课堂标题
              <input
                required
                value={title}
                onChange={(e) => setTitle(e.target.value)}
              />
            </label>
            <label>
              日期
              <input
                type="date"
                required
                value={date}
                onChange={(e) => setDate(e.target.value)}
              />
            </label>
            <div className="inline-actions">
              <button type="submit" value="save" disabled={busy}>
                保存课堂
              </button>
              <button
                type="submit"
                className="primary"
                value="process"
                disabled={busy}
              >
                保存并处理
              </button>
            </div>
          </form>
        )}
        {view === "课堂" &&
          (!lesson ? (
            <>
              <h2>我的课堂</h2>
              <button className="primary" onClick={() => navigate("导入")}>
                导入课堂
              </button>
            </>
          ) : (
            <div
              className={
                panel && !compact ? "workspace with-panel" : "workspace"
              }
            >
              <div className="workspace-content">
                <button
                  className="link-button"
                  onClick={() => navigate(returnView.current)}
                >
                  返回{returnView.current}
                </button>
                <header className="lesson-header">
                  <div>
                    <small>
                      {lesson.course} · {lesson.date}
                      {lesson.archived_at ? " · 已归档" : ""}
                    </small>
                    <h2 ref={pageHeading} tabIndex={-1}>
                      {lesson.title}
                    </h2>
                  </div>
                  {lessonTools(lesson, true)}
                </header>
                <p className="lesson-state" role="status">{lesson.status ?? "待处理"}{lesson.summary_dirty && lesson.summary ? " · 上一版笔记可读" : ""}</p>
                <div className="inline-actions">
                  {!lesson.archived_at && (
                    <>
                      {lesson.status !== "完成" && <button
                        className={!lesson.summary || lesson.summary_dirty ? "primary" : undefined}
                        disabled={busy || lesson.queued}
                        onClick={() => action(() => queueLesson(lesson))}
                      >
                        {lesson.queued
                          ? "正在处理或排队"
                          : lesson.status?.startsWith("处理暂停")
                            ? "重试处理"
                            : lesson.summary_dirty ? "更新笔记" : "处理课堂"}
                      </button>}
                      {localOffer === lesson.id && (
                        <button
                          disabled={busy || lesson.queued}
                          onClick={() =>
                            action(() => queueLesson(lesson, true))
                          }
                        >
                          改为本地处理
                        </button>
                      )}
                      {lesson.status !== "完成" && <button
                        disabled={busy || lesson.queued}
                        onClick={() =>
                          action(() => invoke("import_lesson", { ...lesson }))
                        }
                      >
                        补充资料
                      </button>}
                    </>
                  )}
                  <button onClick={() => ask("")}>课堂答疑</button>
                  {audio && tab !== "转录" && <button className="link-button" aria-pressed={audioOpen}
                    onClick={() => {
                      if (audioOpen) player.current?.pause();
                      setAudioOpen(!audioOpen);
                    }}>{audioOpen ? "收起录音" : "录音"}</button>}
                </div>
                {lesson.status !== "完成" && (
                  <StatusDetails lesson={lesson} signal={signal} />
                )}
                <div className="study-toolbar">
                  <div
                    className="inline-actions lesson-tabs"
                    role="group"
                    aria-label="课堂学习页"
                  >
                    {lessonTabs.map((value) => (
                      <button
                        key={value}
                        aria-pressed={tab === value}
                        onClick={() => {
                          if (panel && !pinned) setPanel(null);
                          setTab(value);
                        }}
                      >
                        {value}
                      </button>
                    ))}
                  </div>
                  {audio && (
                    <div className="player" hidden={!audioOpen && tab !== "转录"}>
                      <label>
                        录音
                        <select
                          value={audio.id}
                          onChange={(e) => {
                            const target = audios.find(
                              (a) => a.id === e.target.value,
                            );
                            if (target) {
                              setSearch("");
                              setPlayhead(0);
                              jump(target, 0, false);
                            }
                          }}
                        >
                          {audios.map((a) => (
                            <option key={a.id} value={a.id}>
                              {a.name}
                            </option>
                          ))}
                        </select>
                      </label>
                      <audio
                        ref={player}
                        key={lesson.id}
                        aria-label={audio.name}
                        controls
                        preload="metadata"
                        src={convertFileSrc(audio.path)}
                        onLoadedMetadata={() => seekReady(audio.id)}
                        onTimeUpdate={(e) =>
                          setPlayhead(e.currentTarget.currentTime)
                        }
                      />
                    </div>
                  )}
                </div>
                {tab === "笔记" && (
                  <div className="reading-column" style={{ fontSize: font }}>
                    {(() => {
                      const previous = lesson.note_versions?.[readVersion];
                      const curated =
                        lesson.summary_version === 2
                          ? lesson.summary
                          : undefined;
                      const tasks = classroomAssignments(lesson);
                      const homework = tasks.filter((item) => item.category === "homework");
                      return (
                        <>
                          {!!lesson.note_versions?.length && <label className="note-version">
                            笔记版本
                            <select value={readVersion} onChange={(event) => setReadVersion(Number(event.target.value))}>
                              <option value="-1">当前可读版本</option>
                              {lesson.note_versions.map((version, index) => (
                                <option value={index} key={index}>历史版本 {index + 1}{version.created_at ? " · " + version.created_at + " UTC" : ""}</option>
                              ))}
                            </select>
                          </label>}
                          {previous ? <section className="history-notes">
                            <h3>历史笔记</h3>
                            {previous.summary.length === 0 && <p>此版本没有笔记条目。</p>}
                            {previous.summary.map((item, index) => (
                              <article className="study-note" key={index}>
                                <h4>{item.topic ?? labels[item.kind ?? "overview"]}</h4>
                                <p>{item.text}</p>
                                {summarySources({...lesson, summary_sources: previous.sources}, item.sources).map(({ref, asset, source}) => (
                                  <button key={ref} onClick={() => showSource(lesson, asset, source.source)}>
                                    来源 · {asset.name} {sourceLocation(rows(lesson, asset)[source.source])}
                                  </button>
                                ))}
                              </article>
                            ))}
                          </section> : <>
                          <h3>课后作业</h3>
                          <p className="quiet-feedback" role="status">{assignmentFeedback}</p>
                          {homework.map((item) => assignmentCard(lesson, item))}
                          {!homework.length && (
                            <p>
                              {lesson.assets.length > 0 &&
                              lesson.assets.every(
                                (asset) =>
                                  lesson.results[asset.id + "/notes"] != null,
                              )
                                ? "没有已确定的课后作业。"
                                : "作业尚未提取完成。"}
                            </p>
                          )}
                          {(["review", "instruction"] as const).map((kind) => {
                            const items = tasks.filter((item) => item.category === kind);
                            return items.length > 0 && <details className="assignment-group" key={kind}>
                              <summary>{assignmentNames[kind]} · {items.length}</summary>
                              {items.map((item) => assignmentCard(lesson, item))}
                            </details>;
                          })}
                          <div role="status">
                            {copyStatus?.lesson === lesson.id &&
                              copyStatus.message}
                          </div>
                          {!curated && lesson.summary && (
                            <section>
                              <h3>课堂速览</h3>
                              {lesson.summary.map((item, index) =>
                                curatedNote(
                                  lesson,
                                  { ...item, kind: "overview" },
                                  index,
                                ),
                              )}
                            </section>
                          )}
                          {curated?.some(
                            (item) => item.kind === "overview",
                          ) && (
                            <section>
                              <h3>课堂速览</h3>
                              {curated
                                .filter((item) => item.kind === "overview")
                                .map((item, index) =>
                                  curatedNote(lesson, item, index),
                                )}
                            </section>
                          )}
                          {curated &&
                            [...studyTopics(curated)].map(([title, items]) => (
                              <section key={title}>
                                <h3>{title}</h3>
                                {items.map((item, index) =>
                                  curatedNote(lesson, item, index),
                                )}
                              </section>
                            ))}
                          {(curated ? ["uncertainty"] : reviewKinds).map(
                            (kind) => {
                              const cards = curated
                                ? curated
                                    .filter((item) => item.kind === kind)
                                    .map((item, index) =>
                                      curatedNote(lesson, item, index),
                                    )
                                : lesson.assets.flatMap((asset) =>
                                    notes(lesson, asset)
                                      .filter((item) => item.kind === kind)
                                      .map((item) => note(lesson, asset, item)),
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
                          </>}
                        </>
                      );
                    })()}
                  </div>
                )}
                {tab === "转录" &&
                  (audio ? transcript(lesson, audio) : <p>课堂暂无录音。</p>)}
                {tab === "资料" && (
                  <div className="reading-column">
                    <h3>导入资料</h3>
                    {lesson.assets.map((a) => (
                      <article key={a.id}>
                        <h4>{a.name}</h4>
                        <small>{(a.size / 1048576).toFixed(2)} MiB</small>
                        {a.kind === "audio" ? (
                          <button
                            onClick={() => {
                              jump(a, 0, false);
                              setTab("转录");
                            }}
                          >
                            查看转录
                          </button>
                        ) : (
                          <>
                            {a.kind === "images" && (
                              <img
                                className="asset-preview"
                                alt={a.name}
                                src={convertFileSrc(a.path)}
                              />
                            )}
                            {rows(lesson, a).map((row, index) => (
                              <div key={index} className="segment-controls">
                                <button
                                  onClick={() => showSource(lesson, a, index)}
                                >
                                  {row.page
                                    ? "查看第 " + row.page + " 页"
                                    : "查看材料证据"}
                                </button>
                                <p>{reading(lesson, a, index)}</p>
                                <Evidence
                                  page={row.text}
                                  confirmed={
                                    lesson.edits[
                                      a.id + "/row/" + index + "/link"
                                    ]
                                  }
                                  save={(value) =>
                                    action(() =>
                                      edit(
                                        lesson,
                                        a.id + "/row/" + index + "/link",
                                        value,
                                      ),
                                    )
                                  }
                                  clips={audios.flatMap((clip) =>
                                    rows(lesson, clip).map((cue, i) => ({
                                      id: clip.id + "-" + i,
                                      name: clip.name,
                                      start: cue.start ?? 0,
                                      text: reading(lesson, clip, i),
                                    })),
                                  )}
                                  onJump={(id) => {
                                    const clip = audios.find((item) =>
                                      id.startsWith(item.id + "-"),
                                    );
                                    if (clip)
                                      showSource(
                                        lesson,
                                        clip,
                                        Number(id.slice(clip.id.length + 1)),
                                      );
                                  }}
                                />
                              </div>
                            ))}
                            {!rows(lesson, a).length && (
                              <p>页面分析尚未保存。</p>
                            )}
                          </>
                        )}
                      </article>
                    ))}
                  </div>
                )}
              </div>
              {panel && (
                <WorkspacePanel
                  compact={compact}
                  title={panel === "来源" ? "来源证据" : "课堂答疑"}
                  close={closePanel}
                >
                  <button
                    aria-pressed={pinned}
                    onClick={() => setPinned(!pinned)}
                  >
                    {pinned ? "已固定" : "固定侧栏"}
                  </button>
                  {panel === "答疑" ? (
                    tutorForm
                  ) : sourceAsset && source && sourceRow ? (
                    <>
                      <h4>{sourceAsset.name}</h4>
                      <p>
                        {sourceRow.page
                          ? "第 " + sourceRow.page + " 页"
                          : sourceRow.start == null
                            ? "时间缺失"
                            : stamp(sourceRow.start)}
                      </p>
                      {sourceRow.preview && (
                        <img
                          className="asset-preview"
                          src={convertFileSrc(sourceRow.preview)}
                          alt={
                            sourceAsset.name + " 第 " + sourceRow.page + " 页"
                          }
                        />
                      )}
                      {sourceRow.page && !sourceRow.preview && (
                        <p>这页的渲染预览已缺失，以下为保留的文字。</p>
                      )}
                      <p>{reading(lesson, sourceAsset, source.row)}</p>
                      <details>
                        <summary>原始识别</summary>
                        <p>{sourceRow.text}</p>
                      </details>
                      {sourceAsset.kind === "audio" &&
                        sourceRow.start != null && (
                          <div className="inline-actions">
                            <button
                              onClick={() =>
                                jump(sourceAsset, sourceRow.start!)
                              }
                            >
                              回听这段
                            </button>
                            <button
                              onClick={() => {
                                setAudioId(sourceAsset.id);
                                setTab("转录");
                                setSearch("");
                                setPanel(null);
                                requestAnimationFrame(() => {
                                  const segment = document.getElementById(
                                    sourceAsset.id + "-" + source.row,
                                  );
                                  if (segment) {
                                    segment.focus();
                                    segment.scrollIntoView({ block: "center" });
                                  } else pageHeading.current?.focus();
                                });
                              }}
                            >
                              在转录中查看
                            </button>
                          </div>
                        )}
                      <button
                        onClick={() =>
                          ask(
                            reading(lesson, sourceAsset, source.row),
                            sourceRow.preview
                              ? {
                                  ref: [lesson.id, sourceAsset.id, source.row],
                                  preview: sourceRow.preview,
                                }
                              : null,
                          )
                        }
                      >
                        就此提问
                      </button>
                    </>
                  ) : (
                    <p>找不到此来源的资料或片段，仍可查看本课堂的其他条目。</p>
                  )}
                </WorkspacePanel>
              )}
            </div>
          ))}
        {view === "作业" && (
          <>
            <h2>课堂作业</h2>
            <div className="inline-actions assignment-toolbar">
              <label>查看{" "}
                <select value={assignmentFilter} onChange={(event) => setAssignmentFilter(event.target.value)}>
                  <option value="homework">课后作业</option>
                  <option value="review">待核对</option>
                  <option value="instruction">随堂要求</option>
                  <option value="all">全部</option>
                </select>
              </label>
              <label>进度{" "}
                <select value={assignmentProgress} onChange={(event) => setAssignmentProgress(event.target.value)}>
                  <option value="all">全部进度</option>
                  <option value="open">未完成</option>
                  <option value="done">已完成</option>
                </select>
              </label>
              <label><input type="checkbox" checked={includeArchivedAssignments}
                onChange={(event) => setIncludeArchivedAssignments(event.target.checked)} /> 包含已归档课堂</label>
            </div>
            <p className="quiet-feedback" role="status">{assignmentFeedback}</p>
            {(() => {
              const groups = data.lessons.filter((l) => includeArchivedAssignments || !l.archived_at)
                .map((l) => ({lesson: l, items: classroomAssignments(l)
                  .filter((item) => assignmentFilter === "all" || item.category === assignmentFilter)
                  .filter((item) => assignmentProgress === "all" || ((item.status === "已完成") === (assignmentProgress === "done")))}))
                .filter(({items}) => items.length > 0);
              if (!groups.length) return <p>此筛选下暂无条目。可切换到待核对或全部查看其他要求。</p>;
              return groups.map(({lesson: l, items}) => (
                <section className="assignment-section" key={l.id}>
                  <h3><button className="link-button" onClick={() => { pick(l); setTab("笔记"); }}>
                    {l.course} · {l.title}{l.archived_at ? " · 已归档" : ""}
                  </button></h3>
                  {items.map((item) => assignmentCard(l, item))}
                </section>
              ));
            })()}
          </>
        )}
        {view === "答疑" && tutorForm}
        {view === "设置" && (
          <>
            <h2>设置</h2>
            <div className="settings-group">
              <h3>外观与阅读</h3>
              <label>
                外观
                <select
                  value={theme}
                  onChange={(e) => {
                    setTheme(e.target.value);
                    localStorage.setItem("classroom.theme", e.target.value);
                  }}
                >
                  <option value="system">跟随 Windows</option>
                  <option value="light">浅色</option>
                  <option value="dark">深色</option>
                </select>
              </label>
              <label>
                阅读正文字号{" "}
                <select
                  value={font}
                  onChange={(e) => {
                    setFont(Number(e.target.value));
                    localStorage.setItem("classroom.font", e.target.value);
                  }}
                >
                  {[15, 16, 18, 20].map((size) => (
                    <option key={size} value={size}>
                      {size} px
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <div className="settings-group">
              <h3>数据与存储</h3>
              <p>应用版本 {data.version ?? "读取中"}</p>
              <p>当前课堂库 · {data.root}</p>
              {data.storage?.message && <p role="status">{data.storage.message}</p>}
              {data.storage?.overridden && <p>当前目录由环境变量指定。</p>}
              <button
                disabled={busy || data.storage?.overridden}
                onClick={() => storageAction(() => checkStorage())}
              >
                检查其他目录
              </button>
              {data.storage?.previous && (
                <button disabled={busy || data.storage.overridden}
                  onClick={() => storageAction(() => checkStorage(data.storage?.previous))}>选择上一个课堂库</button>
              )}
              {storageCandidate && <div className="storage-confirm">
                <h4>{storageCandidate.kind === "empty" ? "创建空课堂库" : "打开现有课堂库"}</h4>
                <p>{storageCandidate.path}</p>
                <p>下一次启动时生效。当前课堂库、素材及任务保留在原位置。</p>
                <div className="inline-actions">
                  <button onClick={() => setStorageCandidate(null)} disabled={busy}>取消</button>
                  <button className="primary" disabled={busy}
                    onClick={() => storageAction(async () => {
                      await invoke("stage_data", { path: storageCandidate.path, initialize: storageCandidate.kind === "empty" });
                      setStorageCandidate(null);
                    })}>确认，下次启动时切换</button>
                </div>
              </div>}
              {data.storage?.pending && <>
                <p role="status">待重启切换到 · {data.storage.pending}</p>
                <button disabled={busy || data.storage.overridden}
                  onClick={() => storageAction(() => invoke("cancel_data_switch"))}>撤销待切换</button>
              </>}
              <div role="alert">{storageError}</div>
              {busy && <p role="status">正在执行设置操作…</p>}
              <p>
                切换数据目录需要重启，文件保留在当前所在位置。课堂详情的更多操作可导出笔记和转录。
              </p>
            </div>
            <div className="settings-group">
              <h3>本地模型与运行环境</h3>
              <button onClick={() => setCheckVersion((v) => v + 1)}>
                重新检查模型与运行环境
              </button>
              {checkError && <p role="alert">{checkError}</p>}
              {!checks && !checkError && <p role="status">正在检查本机配置…</p>}
              {checks && (
                <>
                  <p>
                    {checks.models.every((m) => m.status === "found") &&
                    Object.values(checks.packages).every(Boolean) &&
                    checks.ollama !== false
                      ? "已找到所需文件和依赖"
                      : "需处理 · 补齐下方缺失项后重新检查"}
                  </p>
                  <details>
                    <summary>查看模型与运行环境明细</summary>
                    <h4>模型权重</h4>
                    <p>{checks.modelDir}</p>
                    {checks.models.map((model) => (
                      <p key={model.name}>
                        {model.name} · {model.detail}
                      </p>
                    ))}
                    <h4>Python 运行依赖</h4>
                    <p>{checks.python}</p>
                    {Object.entries(checks.packages).map(([name, found]) => (
                      <p key={name}>
                        {name} · {found ? "已安装" : "缺少依赖"}
                      </p>
                    ))}
                    {checks.ollama === null ? (
                      <p>课堂整理使用云端模型</p>
                    ) : (
                      <p>
                        Ollama ·{" "}
                        {checks.ollama
                          ? "找到指定模型"
                          : "服务未运行或指定模型未下载"}
                      </p>
                    )}
                  </details>
                </>
              )}
            </div>
            <div className="settings-group">
              <h3>云端 AI 与隐私</h3>
              <label>
                云端 API 服务
                <select
                  value={provider}
                  onChange={(e) => {
                    const next = e.target.value as Provider;
                    setProvider(next);
                    setModel(
                      localStorage.getItem("classroom.model." + next) ??
                        defaults[next],
                    );
                    setSecret("");
                    setApiStatus("");
                    setGoUsage(null);
                    localStorage.setItem("classroom.provider", next);
                  }}
                >
                  {(Object.keys(defaults) as Provider[]).map((p) => (
                    <option key={p} value={p}>
                      {providerLabel(p)}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                模型 ID
                <input
                  list={provider === "OpenCode Go" ? "go-models" : undefined}
                  value={model}
                  onChange={(e) => {
                    setModel(e.target.value);
                    setApiStatus("");
                    localStorage.setItem(
                      "classroom.model." + provider,
                      e.target.value,
                    );
                  }}
                />
              </label>
              {provider === "OpenCode Go" && (
                <datalist id="go-models">
                  <option value="deepseek-v4.1-flash" />
                  <option value="deepseek-v4-pro" />
                  <option value="gpt-6-luna" />
                  <option value="kimi-k3" />
                </datalist>
              )}
              {provider === "OpenCode Go" && (
                <details>
                  <summary>高级接口选项</summary>
                  <label>
                    模型接口
                    <select
                      value={goProtocol}
                      onChange={(e) => {
                        setGoProtocol(e.target.value);
                        setApiStatus("");
                        localStorage.setItem(
                          "classroom.goProtocol",
                          e.target.value,
                        );
                      }}
                    >
                      <option value="">自动（GPT 使用 Responses）</option>
                      <option value="chat-completions">Chat Completions</option>
                      <option value="responses">Responses</option>
                    </select>
                  </label>
                </details>
              )}
              <p role="status">
                {keyStatus === "saved"
                  ? "本机已有已保存的 Key"
                  : keyStatus === "legacy"
                    ? "找到旧版保存的 OpenCode Key"
                    : keyStatus === "missing"
                      ? "当前服务尚未保存 Key"
                      : keyStatus === "unavailable"
                        ? "暂时无法读取 Windows 凭据状态"
                        : ""}
              </p>
              {provider === "OpenCode Go" && keyStatus === "legacy" && (
                <label>
                  <input
                    type="checkbox"
                    checked={reuseConsole}
                    onChange={(e) => {
                      setReuseConsole(e.target.checked);
                      setGoUsage(null);
                      setApiStatus("");
                      localStorage.setItem(
                        "classroom.goReuseConsole",
                        String(e.target.checked),
                      );
                    }}
                  />{" "}
                  在 Go 中使用之前保存的 OpenCode Key
                </label>
              )}
              <label>
                <input
                  type="checkbox"
                  checked={cloudLessons}
                  onChange={(e) => {
                    setCloudLessons(e.target.checked);
                    setCloud(e.target.checked);
                    localStorage.setItem(
                      "classroom.cloudLessons",
                      String(e.target.checked),
                    );
                  }}
                />
                课堂整理与笔记使用云端模型
              </label>
              <label>
                {provider} API Key
                <input
                  type="password"
                  autoComplete="off"
                  value={secret}
                  onChange={(e) => setSecret(e.target.value)}
                />
              </label>
              <button
                disabled={!secret || busy}
                onClick={() =>
                  action(async () => {
                    await invoke("store_cloud_key", { key: secret, provider });
                    setKeyStatus("saved");
                    setGoUsage(null);
                    setApiStatus(providerLabel(provider) + " 密钥已保存");
                    setSecret("");
                  })
                }
              >
                保存到 Windows 凭据管理器
              </button>
              {provider === "OpenCode Go" && (
                <>
                  <button
                    disabled={
                      busy ||
                      (keyStatus !== "saved" &&
                        !(reuseConsole && keyStatus === "legacy"))
                    }
                    onClick={() =>
                      action(async () => {
                        setGoUsage(null);
                        setApiStatus("");
                        setGoUsage(
                          await invoke("check_go_usage", { reuseConsole }),
                        );
                        setApiStatus("Go 订阅已验证");
                      })
                    }
                  >
                    验证 Go 订阅并查看用量
                  </button>
                  {goUsage &&
                    Object.entries(goUsage).map(([name, meter]) => (
                      <p key={name}>
                        {usageLabels[name]}已用 {meter.percent}%
                        {meter.status === "rate-limited" ? " · 已达上限" : ""}
                        {meter.resetsAt
                          ? " · " +
                            new Date(meter.resetsAt).toLocaleString() +
                            " 重置"
                          : ""}
                      </p>
                    ))}
                </>
              )}
              <button
                disabled={busy || !model.trim()}
                onClick={() =>
                  action(async () => {
                    setApiStatus("");
                    await invoke("tutor", {
                      context: "",
                      question: "Reply OK.",
                      cloud: true,
                      route,
                      attachment: null,
                    });
                    setApiStatus(
                      providerLabel(provider) + " · " + model + " 模型响应成功",
                    );
                  })
                }
              >
                发送测试问题验证 API
              </button>
              <p>连接测试向所选服务发送「Reply OK.」，可能计入用量。</p>
              <p role="status">{apiStatus}</p>
              <p>
                云端模式可跳过 Ollama
                和本地语言模型下载。语音识别、说话人分离和音频复核仍使用本机模型。处理课件图片时请选择支持视觉输入的模型。
              </p>
            </div>
          </>
        )}
      </main>
    </div>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
