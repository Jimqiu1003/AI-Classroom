import React, { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { Evidence } from "./Evidence";
import { ModelCenter } from "./ModelCenter";
import { ManualNotes, ManualTranscript, type ManualSegment } from "./ManualLessonTools";
import {
  formatTime as stamp,
  StatusDetails,
  WorkspacePanel,
} from "./WorkspaceTools";
import "./style.css";

type RemovedLesson = { id: string; title?: string | null; removed_at: string };
type Asset = {
  storage?: "owned" | "external";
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
type Lesson = {
  summary?: StudyNote[];
  summary_version?: number;
  manual_notes?: string;
  manual_transcripts?: Record<string, ManualSegment[]>;
  summary_dirty?: boolean;
  summary_sources?: Record<string, Note[]>;
  note_versions?: { summary: StudyNote[]; created_at?: string | null; sources?: Record<string, Note[]> }[];
  id: string;
  title: string;
  course: string;
  date: string;
  status: string;
  queued?: boolean;
  job_priority?: number;
  archived_at?: string | null;
  active_step?: string;
  assets: Asset[];
  results: Record<string, unknown>;
  edits: Record<string, string>;
};
type StorageCandidate = { path: string; kind: "existing" | "empty" };
/** One recorded cloud execution. `unknown` means nobody can prove whether the
 * provider ran it, so only the user may decide what happens next. */
type CloudAttempt = {
  attempt_id: string | null;
  attempt_no: number;
  retry_of: string | null;
  stage: string;
  provider: string | null;
  model: string | null;
  state: "pending" | "succeeded" | "failed" | "unknown" | "abandoned";
  error_class: string | null;
  error_http: number | null;
  sent_at: string;
  finished_at: string | null;
  text_chars: number | null;
  images: number | null;
};
const attemptReason: Record<string, string> = {
  pre_send: "请求未发出",
  rejected: "服务端明确拒绝",
  ambiguous: "结果未知（超时或连接中断，可能已计费）",
  result_unusable: "服务端已完成但结果不可用（已产生费用）",
  worker_lost: "处理进程中断（可能已计费）",
};
type Catalog = {
  storage?: { pending?: string; message?: string; overridden?: boolean };
  courses: string[];
  root: string;
  lessons: Lesson[];
  version?: string;
};
const labels: Record<string, string> = {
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
    if (!item.kind || ["overview", "task", "uncertainty"].includes(item.kind))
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
function otherTaskNotes(lesson: Lesson, curated?: StudyNote[]) {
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
  const [unsettled, setUnsettled] = useState<CloudAttempt | null>(null);
  const [cloudAttempts, setCloudAttempts] = useState<CloudAttempt[]>([]);
  const [attemptNote, setAttemptNote] = useState("");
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
  const [statusFilter, setStatusFilter] = useState("全部");
  const [ascending, setAscending] = useState(false);
  const [audioId, setAudioId] = useState("");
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
  const [storageCandidate, setStorageCandidate] = useState<StorageCandidate | null>(null);
  const [storageStatus, setStorageStatus] = useState("");
  const [queueStatus, setQueueStatus] = useState("");
  const [processingProfile, setProcessingProfile] = useState(() => localStorage.getItem("classroom.processingProfile") ?? "");
  const [referenceOriginals, setReferenceOriginals] = useState(false);
  const [removed, setRemoved] = useState<RemovedLesson[]>([]);
  const removedSummary = React.useRef<HTMLElement>(null);
  useEffect(() => {
    if (view !== "设置") return;
    let active = true;
    invoke<RemovedLesson[]>("removed_lessons").then(
      (entries) => { if (active) setRemoved(entries); },
      (error) => { if (active) setError(String(error)); },
    );
    return () => { active = false; };
  }, [view, data.lessons.length]);
  const storageOperation = React.useRef(false);
  const storagePicker = React.useRef<HTMLButtonElement>(null);
  const storagePrompt = React.useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (storageCandidate) storagePrompt.current?.focus();
  }, [storageCandidate]);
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
  const externalIds = lesson?.assets.filter((asset) => asset.storage === "external").map((asset) => asset.id) ?? [];
  const externalLessonId = externalIds.length ? lesson?.id : undefined;
  const externalKey = externalIds.join("/");
  const [externalSources, setExternalSources] = useState<{
    lesson?: string;
    key: string;
    outcomes: Record<string, string | null>;
    error?: string;
  }>({ key: "", outcomes: {} });
  useEffect(() => {
    if (!externalLessonId) return;
    let active = true;
    invoke<Record<string, string | null>>("prepare_external_sources", { id: externalLessonId }).then(
      (outcomes) => {
        if (active) setExternalSources({ lesson: externalLessonId, key: externalKey, outcomes });
      },
      (error) => {
        if (active) setExternalSources({ lesson: externalLessonId, key: externalKey, outcomes: {}, error: String(error) });
      },
    );
    return () => { active = false; };
  }, [externalLessonId, externalKey]);
  function sourceIssue(asset: Asset) {
    if (asset.storage !== "external") return null;
    if (externalSources.lesson !== externalLessonId || externalSources.key !== externalKey) {
      return "正在核验外部原件…";
    }
    return externalSources.error || (externalSources.outcomes[asset.id] ?? null);
  }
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
      invoke<typeof signal>("processing_audio", { id: view === "课堂" ? lesson?.id ?? null : null })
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
  }, [running.length, view, lesson?.id]);

  function navigate(next: string) {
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
    pendingSeek.current = { asset: asset.id, time, play };
    setAudioId(asset.id);
    if (audio?.id === asset.id) seekReady(asset.id);
  }

  function closePanel() {
    setPanel(null);
    requestAnimationFrame(() => {
      if (panelLauncher.current?.isConnected) panelLauncher.current.focus();
      else pageHeading.current?.focus();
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

  function showSource(l: Lesson, a: Asset, index: number) {
    const row = rows(l, a)[index];
    if (l.id !== lesson?.id || view !== "课堂") pick(l);
    if (!panel)
      panelLauncher.current = document.activeElement as HTMLElement | null;
    setSource({ asset: a.id, row: index });
    setPanel("来源");
    if (row?.start !== undefined && a.kind === "audio") jump(a, row.start);
    if (a.kind !== "audio") setTab("资料");
  }

  async function queueLesson(l: Pick<Lesson, "id" | "assets">, local = false) {
    const useCloud = cloudLessons && !local && processingProfile !== "starter";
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
      profile: processingProfile || null,
    });
    setLocalOffer("");
  }

  async function refresh() {
    if (storageOperation.current) return;
    setPending(await invoke<string[]>("dropped_files"));
    const v = await invoke<number>("revision");
    if (v !== lastRevision.current) {
      setData(await invoke<Catalog>("catalog"));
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
    if (storageOperation.current) return;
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
  async function storageAction(operation: () => Promise<void>, refocus = false) {
    if (storageOperation.current) return;
    storageOperation.current = true;
    const trigger = document.activeElement;
    setBusy(true);
    setError("");
    try {
      await operation();
      setData(await invoke<Catalog>("catalog"));
    } catch (error) {
      setError(String(error));
    } finally {
      setBusy(false);
      storageOperation.current = false;
      requestAnimationFrame(() => {
        if (refocus) storagePicker.current?.focus();
        else if (document.activeElement === document.body && trigger instanceof HTMLElement) trigger.focus();
      });
    }
  }
  function edit(l: Lesson, key: string, value: string) {
    return invoke("revise", { id: l.id, key, value });
  }
  function pick(l: Lesson) {
    if (view !== "课堂") returnView.current = view;
    if (l.id !== selected) {
      setAudioId("");
      setPlayhead(0);
      setTab(savedTab(l.id));
      setOriginal(false);
      setSearch("");
      setEditing(null);
      setPanel(null);
      setSource(null);
    }
    select(l.id);
    setView("课堂");
    setContext("");
    setAttachment(null);
    setAnswer("");
  }
  function ask(text: string, image: typeof attachment = null, draft = "") {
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
      <article key={index}>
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
  function markdown(l: Lesson) {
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
  const refreshCloudAttempts = React.useCallback(() => {
    invoke<CloudAttempt[]>("cloud_attempts")
      .then(setCloudAttempts)
      .catch(() => setCloudAttempts([]));
  }, []);
  useEffect(() => {
    if (view === "答疑") refreshCloudAttempts();
  }, [view, refreshCloudAttempts]);
  const questionBox = React.useRef<HTMLTextAreaElement | null>(null);
  /** One question send. Shared by the form and the unknown-attempt buttons so the
   * authorization prompt and the unsettled handling cannot drift apart. */
  const submitQuestion = async () => {
    if (
      cloud &&
      !confirm(
        "授权向 " +
          providerLabel(provider) +
          " / " +
          model +
          " 发送当前显示的材料、附图和问题？\n若结果未知，不会自动重发。",
      )
    )
      return;
    const reply = await invoke<unknown>("tutor", {
      context,
      question,
      cloud,
      route: cloud ? { ...route, session: tutorSession.current } : null,
      attachment: attachment?.ref ?? null,
    });
    const settled =
      reply && typeof reply === "object"
        ? (reply as { status?: string; answer?: unknown; attempt?: CloudAttempt })
        : null;
    // An unsettled earlier attempt is not a failure: nothing was sent.
    if (settled?.status === "unsettled") {
      setUnsettled(settled.attempt ?? null);
      setAnswer("");
    } else {
      setUnsettled(null);
      setAnswer(
        settled?.answer != null
          ? String(settled.answer)
          : typeof reply === "string"
            ? reply
            : "",
      );
    }
    refreshCloudAttempts();
  };
  /** Abandon one unknown attempt as a user decision. `again` only guides the user
   * back to the question box: the ledger stores a one-way fingerprint of the
   * question, never its wording, so the original request cannot be replayed from
   * the record. Re-asking from the box does chain back through `retry_of`. */
  async function decideAttempt(entry: CloudAttempt, again: boolean) {
    const id = entry.attempt_id;
    if (!id) return;
    if (
      !confirm(
        "确认这次云端请求没有执行？\n" +
          (entry.provider ?? "未知服务") +
          " · " +
          (entry.model ?? "未知模型") +
          " · " +
          entry.sent_at +
          "\n标记后记录不再待处理；账本里的原行保留为「已放弃」，不会被删除或改写。",
      )
    )
      return;
    setAttemptNote("");
    await invoke("abandon_attempt", { attemptId: id });
    refreshCloudAttempts();
    setUnsettled((current) => (current?.attempt_id === id ? null : current));
    setAttemptNote(
      again
        ? "已确认这条请求未执行。请核对问题框里的内容后再点「提问」：系统会新建一次尝试并把 retry_of 链回原记录，旧记录保留为「已放弃」。"
        : "已标记为不再重试，这条记录不会再自动发送。",
    );
    if (again) questionBox.current?.focus();
  }
  const tutorForm = (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        action(submitQuestion);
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
          ref={questionBox}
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
      <button disabled={busy}>提问</button>
      <div aria-live="polite">
        {unsettled && (
          <div className="cloud-unsettled">
            <h3>上一次云端请求状态未定</h3>
            <p>
              这一次没有发送。{unsettled.provider ?? "未知服务"} ·{" "}
              {unsettled.model ?? "未知模型"} · {unsettled.sent_at} · 发送约{" "}
              {unsettled.text_chars ?? 0} 字
              {unsettled.images ? "，含图片" : ""}
              。{attemptReason[unsettled.error_class ?? ""] ?? "结局无法确认"}
              。
            </p>
            <p>
              是否重发由你决定：确认服务端没有处理后再重新提问，可能产生第二次费用。
            </p>
          </div>
        )}
        {answer && (
          <>
            <h3>AI 补充讲解</h3>
            <p className="study-note-text">{answer}</p>
          </>
        )}
      </div>
      {cloudAttempts.length > 0 && (
        <section className="cloud-attempts">
          <h3>待处理的云端请求</h3>
          <ul>
            {cloudAttempts.map((entry) => (
              <li key={entry.attempt_id ?? entry.sent_at}>
                {entry.state === "pending" ? "进行中" : "状态未定"} ·{" "}
                {entry.provider ?? "未知服务"} · {entry.model ?? "未知模型"} ·{" "}
                {entry.sent_at} · 发送约 {entry.text_chars ?? 0} 字
                {entry.images ? "，含图片" : ""}
                {entry.error_class
                  ? " · " + (attemptReason[entry.error_class] ?? entry.error_class)
                  : ""}
                {entry.state === "unknown" && entry.attempt_id && (
                  <span className="inline-actions">
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => action(() => decideAttempt(entry, false))}
                    >
                      不再重试
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => action(() => decideAttempt(entry, true))}
                    >
                      确认未执行，请重新提问
                    </button>
                  </span>
                )}
              </li>
            ))}
          </ul>
          <p>
            这些记录不会自动重发，也不会自动删除。进行中的请求要等它结算后才能处置；
            状态未定的请求只能由你决定是否放弃。
          </p>
        </section>
      )}
      {attemptNote && <p role="status">{attemptNote}</p>}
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

  function lessonTools(l: Lesson) {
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
              if (confirm("从课堂库移除本节课？可在设置中恢复，资料和笔记会保留。"))
                action(() => invoke("delete_lesson", { id: l.id }));
            }}
          >
            移除课堂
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
    <main className="app-shell">
      <aside className="app-sidebar">
        <h1>课堂学习伴侣</h1>
        <button
          className="primary import-button"
          onClick={() => navigate("导入")}
        >
          导入课堂
        </button>
        <nav aria-label="应用导航">
          {["首页", "课程库", "课堂", "作业", "处理中心", "答疑"].map((v) => (
            <button
              key={v}
              aria-current={v === view ? "page" : undefined}
              onClick={() => navigate(v)}
            >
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
      <section
        className="app-main"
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
            <h2>{activeLessons.length ? "学习首页" : "开始第一节课堂"}</h2>
            {!activeLessons.length && (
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
            <p role="status">{queueStatus}</p>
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
                    {l.queued && (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => {
                          if (!confirm("终止「" + l.title + "」的处理？原始资料、笔记和已保存的进度会保留。")) return;
                          void action(async () => {
                            await invoke("stop_job", { id: l.id });
                            setQueueStatus(l.title + " 已请求终止。");
                          });
                        }}
                      >终止「{l.title}」</button>
                    )}
                    {l.queued && !l.active_step && (
                      <button
                        type="button"
                        aria-disabled={busy || (l.job_priority ?? 1) === 3}
                        onClick={() => action(async () => {
                          if ((l.job_priority ?? 1) === 3) return;
                          await invoke("set_job_priority", { id: l.id, priority: 3 });
                          setQueueStatus(l.title + " 已提高优先级。");
                        })}
                      >
                        提高「{l.title}」的优先级
                      </button>
                    )}
                    {!l.queued && l.status !== "完成" && (
                      <button
                        disabled={busy}
                        onClick={() => action(() => queueLesson(l))}
                      >
                        {l.status?.startsWith("处理暂停") || l.status === "已终止"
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
                  reference: referenceOriginals,
                });
                if (imported) {
                  const snapshot = await invoke<Catalog>("catalog");
                  const saved = snapshot.lessons.find((l) => l.id === imported);
                  setData(snapshot);
                  if (saved) pick(saved);
                  setTitle("");
                  setReferenceOriginals(false);
                  if (process && saved) await queueLesson(saved);
                }
              });
            }}
          >
            <h2>导入一节课</h2>
            <label>
              <input
                type="checkbox"
                checked={referenceOriginals}
                onChange={(event) => setReferenceOriginals(event.target.checked)}
                aria-describedby="external-source-help"
              />
              引用外部原件
            </label>
            <p id="external-source-help">
              默认将资料复制到课堂库。引用的原件保留在原位置，移动或修改后需重新导入，也不会随课堂库一起备份。
            </p>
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
                  {lessonTools(lesson)}
                </header>
                <p role="status">{lesson.status ?? "待处理"}</p>
                <div className="inline-actions">
                  {!lesson.archived_at && (
                    <>
                      <button
                        className="primary"
                        disabled={busy || lesson.queued}
                        onClick={() => action(() => queueLesson(lesson))}
                      >
                        {lesson.queued
                          ? "正在处理或排队"
                          : lesson.status?.startsWith("处理暂停")
                            ? "重试处理"
                            : "处理课堂"}
                      </button>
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
                      <button
                        disabled={busy || lesson.queued}
                        onClick={() =>
                          action(() => invoke("import_lesson", { ...lesson }))
                        }
                      >
                        补充资料
                      </button>
                    </>
                  )}
                  <button onClick={() => ask("")}>课堂答疑</button>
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
                    <div className="player">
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
                        src={sourceIssue(audio) ? undefined : convertFileSrc(audio.path)}
                        onLoadedMetadata={() => seekReady(audio.id)}
                        onTimeUpdate={(e) =>
                          setPlayhead(e.currentTarget.currentTime)
                        }
                      />
                      {sourceIssue(audio) && <p role="status">{sourceIssue(audio)}</p>}
                    </div>
                  )}
                </div>
                {tab === "笔记" && (
                  <div className="reading-column" style={{ fontSize: font }}>
                    <ManualNotes
                      key={lesson.id}
                      initial={lesson.manual_notes ?? ""}
                      busy={busy}
                      save={(text, done) =>
                        action(async () => {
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
                              {version.summary.map((item, noteIndex) => (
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
                      ).map(({ asset, source }) => note(lesson, asset, source));
                      return (
                        <>
                          <h3>作业与要求</h3>
                          {tasks.map((item, index) =>
                            curatedNote(lesson, item, index),
                          )}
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
                        </>
                      );
                    })()}
                  </div>
                )}
                {tab === "转录" && (
                  audio ? (
                    <>
                      {transcript(lesson, audio)}
                      <ManualTranscript
                        key={audio.id}
                        segments={lesson.manual_transcripts?.[audio.id] ?? []}
                        playhead={playhead}
                        busy={busy}
                        save={(segment, start, text, done) =>
                          action(async () => {
                            await invoke("save_manual_segment", { id: lesson.id, asset: audio.id, segment, start, text });
                            done();
                          })
                        }
                      />
                    </>
                  ) : <p>课堂暂无录音。</p>
                )}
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
                            {sourceIssue(a) && <p>{sourceIssue(a)}</p>}
                            {a.kind === "images" && !sourceIssue(a) && (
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
            {data.lessons.map((l) => {
              const tasks = l.assets.flatMap((a) =>
                notes(l, a)
                  .filter((n) => n.kind === "task")
                  .map((n) => note(l, a, n)),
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
            {!data.lessons.some((l) =>
              l.assets.some((a) => notes(l, a).some((n) => n.kind === "task")),
            ) && <p>暂无已提取的任务。</p>}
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
              <p>数据目录 · {data.root}</p>
              <button
                ref={storagePicker}
                disabled={busy || data.storage?.overridden}
                onClick={() =>
                  storageAction(async () => {
                    const folder = await invoke<string | null>("choose_data");
                    if (!folder) return;
                    const candidate = await invoke<StorageCandidate>("inspect_data", { path: folder });
                    setStorageCandidate(candidate);
                    setStorageStatus("已检查所选目录，请确认切换。");
                  })
                }
              >
                选择数据根目录
              </button>
              {storageCandidate && (
                <fieldset>
                  <legend>确认切换课堂库</legend>
                  <p ref={storagePrompt} tabIndex={-1}>
                    {storageCandidate.kind === "existing" ? "使用已有课堂库" : "在空目录创建课堂库"} · {storageCandidate.path}
                  </p>
                  <button
                    disabled={busy}
                    onClick={() =>
                      storageAction(async () => {
                        await invoke("stage_data", {
                          path: storageCandidate.path,
                          initialize: storageCandidate.kind === "empty",
                        });
                        setStorageCandidate(null);
                        setStorageStatus("切换已安排，下次启动时生效。");
                      }, true)
                    }
                  >
                    确认，下次启动时切换
                  </button>
                  <button
                    disabled={busy}
                    onClick={() => {
                      setStorageCandidate(null);
                      setStorageStatus("已取消本次选择。");
                      requestAnimationFrame(() => storagePicker.current?.focus());
                    }}
                  >
                    取消
                  </button>
                </fieldset>
              )}
              {data.storage?.overridden && <p>当前数据目录由启动参数指定。</p>}
              {data.storage?.message && <p>{data.storage.message}</p>}
              {data.storage?.pending && (
                <>
                  <p>等待重启 · {data.storage.pending}</p>
                  <button
                    disabled={busy || data.storage.overridden}
                    onClick={() =>
                      storageAction(async () => {
                        await invoke("cancel_data_switch");
                        setStorageStatus("已撤销待切换的课堂库。");
                      }, true)
                    }
                  >
                    撤销待切换
                  </button>
                </>
              )}
              <button
                disabled={busy}
                onClick={() =>
                  storageAction(async () => {
                    const folder = await invoke<string | null>("backup_data");
                    if (folder) setStorageStatus("已备份课堂库到 " + folder);
                  })
                }
              >
                备份课堂库
              </button>
              <button
                disabled={busy}
                onClick={() =>
                  storageAction(async () => {
                    const folder = await invoke<string | null>("restore_data");
                    if (!folder) return;
                    setStorageStatus("已恢复到新目录 · " + folder);
                    if (!data.storage?.overridden) {
                      const candidate = await invoke<StorageCandidate>("inspect_data", { path: folder });
                      setStorageCandidate(candidate);
                    }
                  })
                }
              >
                恢复到新目录
              </button>
              <details>
                <summary ref={removedSummary}>已移除的课堂</summary>
                {removed.length === 0 && <p>没有可恢复的课堂。</p>}
                <ul>
                  {removed.map((entry) => (
                    <li key={entry.id}>
                      <span>{entry.title || "未命名课堂"} · {entry.removed_at}</span>{" "}
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() =>
                          storageAction(async () => {
                            await invoke("restore_lesson", { id: entry.id });
                            setRemoved((entries) => entries.filter((item) => item.id !== entry.id));
                            setStorageStatus("课堂已恢复。");
                            requestAnimationFrame(() => {
                              if (document.activeElement === document.body) removedSummary.current?.focus();
                            });
                          })
                        }
                      >
                        恢复 {entry.title || "未命名课堂"}
                      </button>
                    </li>
                  ))}
                </ul>
              </details>
              <p role="status">{storageStatus}</p>
              <p>
                切换数据目录需要重启，文件保留在当前所在位置。课堂详情的更多操作可导出笔记和转录。
              </p>
            </div>
            <div className="settings-group">
              <h3>本地模型与运行环境</h3>
              <ModelCenter />
              <label>
                新任务的处理配置
                <select
                  value={processingProfile}
                  onChange={(event) => {
                    setProcessingProfile(event.target.value);
                    localStorage.setItem("classroom.processingProfile", event.target.value);
                  }}
                >
                  <option value="">跟随本机运行配置</option>
                  <option value="starter">Starter · CPU 英语转录</option>
                  <option value="qwen">Full · Qwen 完整流程</option>
                  <option value="whisper">Full · Whisper 完整流程</option>
                </select>
              </label>
              <p>下次排队时使用此配置。Starter 只转录音频。</p>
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
                    const reply = await invoke<{ status?: string } | null>(
                      "tutor",
                      {
                        context: "",
                        question: "Reply OK.",
                        cloud: true,
                        route,
                        attachment: null,
                      },
                    );
                    setApiStatus(
                      reply && typeof reply === "object"
                        ? reply.status === "unsettled"
                          ? "上一次云端请求状态未定，已跳过测试。请先处理云端请求记录。"
                          : providerLabel(provider) + " · " + model + " 模型响应成功"
                        : providerLabel(provider) + " · " + model + " 模型响应成功",
                    );
                    refreshCloudAttempts();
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
      </section>
    </main>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
