import React, { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { Evidence } from "./Evidence";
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
  text: string;
  start?: number;
  end?: number;
  page?: number;
};
type Note = { kind: string; text: string; source: number };
type Speaker = { start: number; end: number; speaker: string };
type Lesson = {
  summary?: { text: string; sources: string[] }[];
  id: string;
  title: string;
  course: string;
  date: string;
  status: string;
  queued?: boolean;
  assets: Asset[];
  results: Record<string, unknown>;
  edits: Record<string, string>;
};
type Catalog = { courses: string[]; root: string; lessons: Lesson[] };
const labels: Record<string, string> = {
  overview: "课堂速览",
  task: "要求与作业",
  knowledge: "知识点",
  vocabulary: "英语词汇",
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
function stamp(t: number) {
  return Math.floor(t / 60) + ":" + String(Math.floor(t % 60)).padStart(2, "0");
}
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
    [selected, select] = useState(""),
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
  const [pending, setPending] = useState<string[]>([]),
    [checks, setChecks] = useState<ModelChecks | null>(null),
    [secret, setSecret] = useState("");
  const [attachment, setAttachment] = useState<{
    ref: [string, string, number];
    preview: string;
  } | null>(null);
  const [deep, setDeep] = useState(false);
  const lastRevision = React.useRef(-1);
  const [selectedRoot, setSelectedRoot] = useState("");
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
  const lesson = data.lessons.find((l) => l.id === selected) ?? data.lessons[0];
  async function refresh() {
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
  function edit(l: Lesson, key: string, value: string) {
    return invoke("revise", { id: l.id, key, value });
  }
  function pick(l: Lesson) {
    select(l.id);
    setView("课堂");
    setContext("");
    setAttachment(null);
    setAnswer("");
  }
  function ask(text: string, image: typeof attachment = null) {
    setAttachment(image);
    setQuestion("");
    setContext(text);
    setAnswer("");
    setCloud(cloudLessons);
    setView("答疑");
  }
  function note(l: Lesson, a: Asset, n: Note) {
    const key = noteKey(a, n),
      text = l.edits[key] ?? n.text,
      r = rows(l, a)[n.source];
    return (
      <article id={a.id + "-note-" + notes(l, a).indexOf(n)} key={key}>
        <strong>{labels[n.kind]}</strong>
        <p>{text}</p>
        <button
          onClick={() => {
            pick(l);
            setDeep(true);
            setTimeout(
              () =>
                document
                  .getElementById(a.id + "-" + n.source)
                  ?.scrollIntoView(),
              100,
            );
          }}
        >
          来源 · {a.name} {r?.page ? "p." + r.page : stamp(r?.start ?? 0)}
        </button>{" "}
        <button
          onClick={() =>
            ask(
              text + "\n" + (r?.text ?? ""),
              r?.preview
                ? { ref: [l.id, a.id, n.source], preview: r.preview }
                : null,
            )
          }
        >
          提问
        </button>{" "}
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
    return [
      "# " + l.course + " · " + l.title,
      l.date,
      ...(l.summary ?? []).map((s) => "速览 · " + s.text),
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
  return (
    <main>
      <aside>
        <h1>课堂学习伴侣</h1>
        <nav>
          {["首页", "课程库", "课堂", "导入", "任务", "答疑", "设置"].map(
            (v) => (
              <button
                key={v}
                aria-current={v === view ? "page" : undefined}
                onClick={() => setView(v)}
              >
                {v}
              </button>
            ),
          )}
        </nav>
        <label>
          查找课堂
          <input
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder="课程、日期或标题"
          />
        </label>
        {data.lessons
          .filter((l) => (l.course + l.date + l.title).includes(filter))
          .map((l) => (
            <button className="lesson" key={l.id} onClick={() => pick(l)}>
              {l.title}
              <small>
                {l.course} · {l.date}
              </small>
            </button>
          ))}
      </aside>
      <section>
        <div role="alert">{error}</div>
        {view === "首页" && (
          <>
            <h2>学习首页</h2>
            <p>
              {data.courses.length} 门课程 · {data.lessons.length} 节课堂
            </p>
            <button onClick={() => setView("导入")}>导入课堂</button>{" "}
            <button onClick={() => setView("任务")}>查看作业</button>
            <h3>最近课堂</h3>
            {data.lessons.slice(0, 6).map((l) => (
              <article key={l.id}>
                <small>
                  {l.course} · {l.date}
                </small>
                <button onClick={() => pick(l)}>{l.title}</button>
                <p>{l.status}</p>
              </article>
            ))}
          </>
        )}
        {view === "课程库" && (
          <>
            <h2>课程库</h2>
            <button
              onClick={() => {
                const name = prompt("课程名称");
                if (name) action(() => invoke("create_course", { name }));
              }}
            >
              新建课程
            </button>
            {data.courses.map((name) => (
              <article key={name}>
                <h3>{name}</h3>
                {data.lessons
                  .filter((l) => l.course === name)
                  .map((l) => (
                    <button key={l.id} onClick={() => pick(l)}>
                      {l.date} · {l.title}
                    </button>
                  ))}
              </article>
            ))}
          </>
        )}{" "}
        {view === "导入" && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              action(async () => {
                const imported = await invoke<string | null>("import_lesson", {
                  id: null,
                  course,
                  title,
                  date,
                });
                if (imported) {
                  setView("课堂");
                  select(imported);
                  setTitle("");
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
            <button disabled={busy}>
              {pending.length ? "导入以上文件" : "选择录音和课件"}
            </button>
          </form>
        )}
        {view === "课堂" &&
          (!lesson ? (
            <>
              <h2>我的课堂</h2>
              <p>导入一段课堂录音，开始整理第一节课。</p>
              <button onClick={() => setView("导入")}>导入课堂</button>
            </>
          ) : (
            <>
              <small>
                {lesson.course} · {lesson.date}
              </small>
              <h2>{lesson.title}</h2>
              <button
                onClick={() => {
                  const title = prompt("课堂标题", lesson.title);
                  if (title)
                    action(() =>
                      invoke("rename_lesson", { id: lesson.id, title }),
                    );
                }}
              >
                编辑标题
              </button>
              <p role="status">{lesson.status ?? "待处理"}</p>
              <button
                disabled={busy || lesson.queued}
                onClick={() =>
                  action(async () => {
                    if (
                      cloudLessons &&
                      !confirm(
                        "授权 " +
                          providerLabel(provider) +
                          " / " +
                          model +
                          " 处理本节课的转录、提取结果、课件文字和渲染页面？原始音频保留在本机。\n" +
                          lesson.assets.map((a) => a.name).join("\n"),
                      )
                    )
                      return;
                    await invoke("enqueue", {
                      id: lesson.id,
                      route: cloudLessons ? route : null,
                      assets: lesson.assets.map((a) => a.id),
                    });
                  })
                }
              >
                {lesson.queued
                  ? "正在处理或排队"
                  : lesson.status?.startsWith("处理暂停")
                    ? "重试处理"
                    : "处理课堂"}
              </button>{" "}
              <button
                disabled={busy || lesson.queued}
                onClick={() =>
                  action(() => invoke("import_lesson", { ...lesson }))
                }
              >
                补充资料
              </button>{" "}
              <button
                onClick={() =>
                  action(() =>
                    invoke("export_text", { text: markdown(lesson) }),
                  )
                }
              >
                导出 Markdown
              </button>{" "}
              <button
                disabled={busy || lesson.queued}
                onClick={() => {
                  if (confirm("删除本节课堂的导入副本、修订、笔记与任务？"))
                    action(() => invoke("delete_lesson", { id: lesson.id }));
                }}
              >
                删除课堂
              </button>{" "}
              <button
                onClick={() =>
                  action(() =>
                    invoke("export_text", {
                      text: lesson.assets
                        .filter((a) => a.kind === "audio")
                        .flatMap((a) => [
                          a.name,
                          ...rows(lesson, a).map(
                            (r, i) =>
                              stamp(r.start ?? 0) + " " + reading(lesson, a, i),
                          ),
                        ])
                        .join("\n"),
                    }),
                  )
                }
              >
                导出转录
              </button>
              {lesson.summary && (
                <>
                  <h3>课堂速览</h3>
                  {lesson.summary.map((x, i) => (
                    <article key={i}>
                      <p>{x.text}</p>
                      {x.sources.map((ref) => (
                        <a key={ref} href={"#" + ref.replace("/", "-note-")}>
                          {" "}
                          查看依据{" "}
                        </a>
                      ))}
                    </article>
                  ))}
                </>
              )}
              <button aria-pressed={deep} onClick={() => setDeep(!deep)}>
                {deep ? "收起完整记录" : "展开完整记录"}
              </button>
              {lesson.assets.map((a) => (
                <div key={a.id}>
                  <h3>{a.name}</h3>
                  <small>{(a.size / 1048576).toFixed(2)} MiB</small>
                  {a.kind === "images" && (
                    <img
                      alt={a.name}
                      style={{ maxWidth: "100%" }}
                      src={convertFileSrc(a.path)}
                    />
                  )}
                  {a.kind === "audio" && (
                    <audio
                      id={a.id}
                      controls
                      preload="none"
                      src={convertFileSrc(a.path)}
                    />
                  )}
                  {notes(lesson, a).map((n) => note(lesson, a, n))}
                  {deep &&
                    rows(lesson, a).map((r, i) => {
                      const key = a.id + "/row/" + i;
                      const speakers = (
                        (lesson.results[a.id + "/speakers"] as Speaker[]) || []
                      ).filter(
                        (s) => s.start < (r.end ?? 0) && s.end > (r.start ?? 0),
                      );
                      return (
                        <article id={a.id + "-" + i} key={i}>
                          <button
                            onClick={() => {
                              const player = document.getElementById(
                                a.id,
                              ) as HTMLAudioElement | null;
                              if (player) {
                                player.currentTime = r.start ?? 0;
                                player.play().catch((e) => setError(String(e)));
                              }
                            }}
                          >
                            {r.page
                              ? "第 " + r.page + " 页"
                              : stamp(r.start ?? 0)}
                          </button>
                          {[...new Set(speakers.map((s) => s.speaker))].map(
                            (s) => (
                              <button
                                key={s}
                                onClick={() => {
                                  const name = prompt(
                                    "确认说话人",
                                    lesson.edits[a.id + "/" + s] ?? s,
                                  );
                                  if (name)
                                    action(() =>
                                      edit(lesson, a.id + "/" + s, name),
                                    );
                                }}
                              >
                                {lesson.edits[a.id + "/" + s] ?? s}
                              </button>
                            ),
                          )}
                          {a.kind === "audio" && (
                            <button
                              onClick={() => {
                                const v = prompt(
                                  "此片段说话人（可填老师、学生或无法确认）",
                                  lesson.edits[a.id + "/speaker-row/" + i] ??
                                    "",
                                );
                                if (v)
                                  action(() =>
                                    edit(lesson, a.id + "/speaker-row/" + i, v),
                                  );
                              }}
                            >
                              {lesson.edits[a.id + "/speaker-row/" + i] ??
                                "修正此段归属"}
                            </button>
                          )}
                          {r.preview && (
                            <details>
                              <summary>查看原始页面</summary>
                              <img
                                alt={"第 " + r.page + " 页"}
                                style={{ maxWidth: "100%" }}
                                src={convertFileSrc(r.preview)}
                              />
                            </details>
                          )}
                          <p>{reading(lesson, a, i)}</p>
                          {(
                            lesson.results[a.id + "/verify"] as
                              | { alternatives?: Record<string, string> }
                              | undefined
                          )?.alternatives?.[i] && (
                            <p>
                              第二引擎复核 ·{" "}
                              {
                                (
                                  lesson.results[a.id + "/verify"] as {
                                    alternatives: Record<string, string>;
                                  }
                                ).alternatives[i]
                              }
                            </p>
                          )}
                          {a.kind === "audio" && (
                            <button
                              disabled={busy}
                              onClick={() =>
                                action(async () => {
                                  const other = await invoke<string>(
                                    "review_segment",
                                    { id: lesson.id, aid: a.id, index: i },
                                  );
                                  const v = prompt(
                                    "Whisper 复核结果，可编辑后确认",
                                    other,
                                  );
                                  if (v) await edit(lesson, key, v);
                                })
                              }
                            >
                              二次识别
                            </button>
                          )}
                          <>
                            {r.page && (
                              <Evidence
                                page={r.text}
                                confirmed={lesson.edits[key + "/link"]}
                                save={(v) =>
                                  action(() => edit(lesson, key + "/link", v))
                                }
                                clips={lesson.assets
                                  .filter((x) => x.kind === "audio")
                                  .flatMap((x) =>
                                    rows(lesson, x).map((v, j) => ({
                                      id: x.id + "-" + j,
                                      name: x.name,
                                      start: v.start ?? 0,
                                      text: reading(lesson, x, j),
                                    })),
                                  )}
                              />
                            )}
                          </>
                          <details>
                            <summary>原始识别</summary>
                            {r.text}
                          </details>
                          <button
                            onClick={() => {
                              const val = prompt(
                                "修订阅读版",
                                reading(lesson, a, i),
                              );
                              if (val) action(() => edit(lesson, key, val));
                            }}
                          >
                            纠正
                          </button>{" "}
                          <button
                            onClick={() =>
                              ask(
                                reading(lesson, a, i),
                                r.preview
                                  ? {
                                      ref: [lesson.id, a.id, i],
                                      preview: r.preview,
                                    }
                                  : null,
                              )
                            }
                          >
                            就此提问
                          </button>
                        </article>
                      );
                    })}
                </div>
              ))}
            </>
          ))}
        {view === "任务" && (
          <>
            <h2>课堂任务</h2>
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
        {view === "答疑" && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              action(async () => {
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
                setAnswer(
                  await invoke("tutor", {
                    context,
                    question,
                    cloud,
                    route: cloud
                      ? { ...route, session: tutorSession.current }
                      : null,
                    attachment: attachment?.ref ?? null,
                  }),
                );
              });
            }}
          >
            <h2>课堂答疑</h2>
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
            <button disabled={busy}>提问</button>
            <p>{answer}</p>
            {answer && (
              <button
                type="button"
                onClick={() => {
                  setContext(
                    context +
                      "\n上一轮问题：" +
                      question +
                      "\nAI 补充：" +
                      answer,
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
        )}
        {view === "设置" && (
          <>
            <h2>本机配置</h2>
            <p>数据目录 · {data.root}</p>
            <button
              onClick={() =>
                action(async () => {
                  const folder = await invoke<string | null>("choose_data");
                  if (folder) setSelectedRoot(folder);
                })
              }
            >
              选择数据根目录
            </button>
            {selectedRoot && <p role="status">重启后使用 {selectedRoot}</p>}
            <div>
              <button onClick={() => setCheckVersion((v) => v + 1)}>
                重新检查模型与运行环境
              </button>
              {checkError && <p role="alert">{checkError}</p>}
              {!checks && !checkError && <p role="status">正在检查本机配置…</p>}
              {checks && (
                <>
                  <h3>模型权重</h3>
                  <p>{checks.modelDir}</p>
                  {checks.models.map((model) => (
                    <p key={model.name}>
                      {model.name} · {model.detail}
                    </p>
                  ))}
                  <h3>Python 运行依赖</h3>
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
                </>
              )}
            </div>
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
            <p role="status">{apiStatus}</p>
            <p>
              云端模式可跳过 Ollama
              和本地语言模型下载。语音识别、说话人分离和音频复核仍使用本机模型。处理课件图片时请选择支持视觉输入的模型。
            </p>
          </>
        )}
      </section>
    </main>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
