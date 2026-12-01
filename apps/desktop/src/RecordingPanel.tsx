import React from "react";
import { invoke } from "@tauri-apps/api/core";

/**
 * 原生录音面板。
 *
 * 一个页面承担四个阶段：待录、录音中、刚录完、有待恢复的录音。它们互斥出现，
 * 所以放在一起比分四个页面更容易让人看懂"现在处于什么状态"。
 *
 * 电平走单独的轮询而不是事件流：任务书要求不把 PCM 或每个音频块推给前端，
 * 每秒读几次状态就够画一条电平条。
 */

type Device = {
  id: string;
  name: string;
  is_default: boolean;
  id_is_stable: boolean;
  backend: string;
};

type Level = { peak: number; rms: number };

type Status = {
  state: string;
  session_id: string | null;
  elapsed_seconds: number;
  sample_rate: number;
  channels: number;
  device_name: string | null;
  course: string | null;
  title: string | null;
  level: Level;
  overflowed: boolean;
  written_frames: number;
};

/** 磁盘上真实有多少音频。由后端读 WAV 头算出，不是清单里的数。 */
type RecoveredAudio = {
  duration_seconds: number;
  byte_size: number;
  sample_rate: number;
  channels: number;
  frames: number;
};

type Recoverable = {
  manifest: {
    session_id: string;
    status: string;
    course: string;
    title: string;
    date: string;
    device_name: string;
    sample_rate: number;
    channels: number;
    captured_frames: number;
    dropped_frames: number;
    interrupted_reason: string | null;
  };
  /** 文件读不出来时是 null——那意味着只剩清单，救不回音频。 */
  audio: RecoveredAudio | null;
  /** 需要提醒用户的事。有值不代表不能救。 */
  problem: string | null;
  path: string;
};

type StopResult = {
  session_id: string;
  audio_path: string;
  duration_seconds: number;
  byte_size: number;
  sample_rate: number;
  channels: number;
  complete: boolean;
  warning: string | null;
};

const STATE_LABEL: Record<string, string> = {
  idle: "待录",
  preparing: "准备中",
  recording: "录音中",
  finalizing: "收尾中",
  validating: "校验中",
  importing: "导入中",
  completed: "已完成",
  interrupted: "已中断",
};

function formatClock(seconds: number): string {
  const total = Math.max(0, Math.floor(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
}

function formatSize(bytes: number): string {
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function today(): string {
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

export function RecordingPanel({
  courses,
  onCreated,
}: {
  courses: string[];
  /** 导入成功后跳到那节课。 */
  onCreated: (lessonId: string) => void;
}) {
  const [devices, setDevices] = React.useState<Device[]>([]);
  const [permission, setPermission] = React.useState<string>("unknown");
  const [status, setStatus] = React.useState<Status | null>(null);
  const [recoverable, setRecoverable] = React.useState<Recoverable[]>([]);
  const [result, setResult] = React.useState<StopResult | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [busy, setBusy] = React.useState(false);

  const [course, setCourse] = React.useState(courses[0] ?? "");
  const [title, setTitle] = React.useState("");
  const [date, setDate] = React.useState(today());
  const [device, setDevice] = React.useState<string>("");

  const recording = status?.state === "recording";
  const active = recording || status?.state === "preparing";

  const refresh = React.useCallback(async () => {
    try {
      const [next, found] = await Promise.all([
        invoke<Status>("recording_status"),
        invoke<Recoverable[]>("recording_recoverable"),
      ]);
      setStatus(next);
      // 正在录的时候不去扫恢复列表：那会每秒读一次磁盘目录，没必要。
      if (next.state === "idle" || next.state === "completed") {
        setRecoverable(found);
      }
    } catch (reason) {
      setError(String(reason));
    }
  }, []);

  React.useEffect(() => {
    void (async () => {
      try {
        const [list, perm] = await Promise.all([
          invoke<Device[]>("list_recording_devices"),
          invoke<string>("recording_permission_status"),
        ]);
        setDevices(list);
        setPermission(perm);
        const preferred = list.find((d) => d.is_default) ?? list[0];
        if (preferred) setDevice(preferred.id);
      } catch (reason) {
        setError(String(reason));
      }
    })();
    void refresh();
  }, [refresh]);

  // 电平要勤读，整个状态不用。录音中 150ms 一次，其余时候不轮询。
  React.useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => void refresh(), 200);
    return () => window.clearInterval(timer);
  }, [active, refresh]);

  React.useEffect(() => {
    if (course === "" && courses.length > 0) setCourse(courses[0]);
  }, [courses, course]);

  async function start() {
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      const next = await invoke<Status>("recording_start", {
        request: {
          course,
          title: title.trim() || `课堂录音 ${date}`,
          date,
          device: device || null,
        },
      });
      setStatus(next);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  async function stop() {
    setBusy(true);
    setError(null);
    try {
      const stopped = await invoke<StopResult>("recording_stop");
      setResult(stopped);
      setStatus(await invoke<Status>("recording_status"));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  async function importLesson(sessionId: string) {
    setBusy(true);
    setError(null);
    try {
      const lessonId = await invoke<string>("recording_import", { sessionId });
      setResult(null);
      await refresh();
      onCreated(lessonId);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  /**
   * 恢复并保存：两步。
   *
   * 第一步让后端按文件里的真实内容修正清单并改成 `.wav`，第二步才导入。
   * 分两步是因为用户该在**看到时长之后**再决定要不要建课堂——直接导入等于
   * 让一个可能只有 3 秒的文件悄悄变成一节课堂。
   */
  async function recoverAndSave(sessionId: string) {
    setBusy(true);
    setError(null);
    try {
      await invoke("recording_recover", { sessionId });
      // 准备完成，重新扫一次拿到修正后的时长，让结果卡显示真实值。
      await refresh();
      const lessonId = await invoke<string>("recording_import", { sessionId });
      await refresh();
      onCreated(lessonId);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  async function discard(sessionId: string) {
    setBusy(true);
    setError(null);
    try {
      await invoke("recording_discard", { sessionId });
      await refresh();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  const level = status?.level ?? { peak: 0, rms: 0 };
  const peakPercent = Math.round(Math.min(1, level.peak) * 100);
  const rmsPercent = Math.round(Math.min(1, level.rms) * 100);

  return (
    <section className="recording-panel">
      <header className="recording-head">
        <h2>录音</h2>
        <p className="recording-sub">
          用系统麦克风直接在课堂里录音。录完自动建成一节课堂，接着走现有的 AI 处理。
        </p>
      </header>

      {error && (
        <div className="recording-error" role="alert">
          {error}
        </div>
      )}

      {/* 有待恢复的录音时，先处理它们——不处理就看不出来新录音的入口在哪。 */}
      {recoverable.length > 0 && !active && (
        <div className="recording-recovery">
          <h3>有 {recoverable.length} 段录音没有收尾</h3>
          <p className="recording-sub">
            上次录音过程中应用退出了。这些录音还在硬盘上，没有导入任何课堂。
            下面显示的是**文件里实际有多少音频**，不是清单里记的数。
          </p>
          {recoverable.map((item) => {
            const m = item.manifest;
            const audio = item.audio;
            return (
              <div key={m.session_id} className="recovery-row">
                <div>
                  <strong>{m.title}</strong>
                  <span className="recovery-meta">
                    {m.course} · {m.date}
                    {audio ? (
                      <>
                        {" · "}
                        {formatClock(audio.duration_seconds)} ·{" "}
                        {formatSize(audio.byte_size)} · {audio.sample_rate} Hz /{" "}
                        {audio.channels} ch
                      </>
                    ) : (
                      <> · 文件不可读</>
                    )}
                  </span>
                  {item.problem && (
                    <span className="recovery-reason">{item.problem}</span>
                  )}
                  <details className="recovery-detail">
                    <summary>查看文件信息</summary>
                    <dl>
                      <div>
                        <dt>路径</dt>
                        <dd className="mono">{item.path}</dd>
                      </div>
                      <div>
                        <dt>设备</dt>
                        <dd>{m.device_name}</dd>
                      </div>
                      <div>
                        <dt>清单记录</dt>
                        <dd>
                          {formatClock(m.captured_frames / Math.max(1, m.sample_rate))}
                          {audio && (
                            <>
                              　（文件实际{" "}
                              {formatClock(audio.duration_seconds)}）
                            </>
                          )}
                        </dd>
                      </div>
                      <div>
                        <dt>丢帧</dt>
                        <dd>{m.dropped_frames}</dd>
                      </div>
                    </dl>
                  </details>
                </div>
                <div className="recovery-actions">
                  <button
                    className="primary"
                    disabled={busy || !audio || (audio?.frames ?? 0) === 0}
                    onClick={() => void recoverAndSave(m.session_id)}
                    title={
                      audio && audio.frames > 0
                        ? "先把文件整理成可导入状态，再建课堂"
                        : "文件里没有音频，无法保存"
                    }
                  >
                    恢复并保存
                  </button>
                  <button
                    disabled={busy}
                    onClick={() => void discard(m.session_id)}
                  >
                    丢弃
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* 刚录完：结果卡。 */}
      {result && !active && (
        <div className={`recording-result ${result.complete ? "" : "incomplete"}`}>
          <h3>{result.complete ? "录音完成" : "录音不完整"}</h3>
          <dl className="result-grid">
            <div>
              <dt>时长</dt>
              <dd>{formatClock(result.duration_seconds)}</dd>
            </div>
            <div>
              <dt>文件大小</dt>
              <dd>{formatSize(result.byte_size)}</dd>
            </div>
            <div>
              <dt>格式</dt>
              <dd>
                {result.sample_rate} Hz / {result.channels} ch / 16-bit
              </dd>
            </div>
            <div>
              <dt>完整性</dt>
              <dd>{result.complete ? "通过校验" : "有问题"}</dd>
            </div>
          </dl>
          {result.warning && (
            <p className="result-warning">{result.warning}</p>
          )}
          <div className="result-actions">
            <button
              className="primary"
              disabled={busy}
              onClick={() => void importLesson(result.session_id)}
            >
              创建课堂
            </button>
            <button
              disabled={busy}
              onClick={() => void discard(result.session_id)}
            >
              丢弃这段录音
            </button>
          </div>
          {!result.complete && (
            <p className="recording-sub">
              不完整的录音仍然可以保存——已写入的部分是有效的，只是可能比实际短。
            </p>
          )}
        </div>
      )}

      {/* 待录或录音中。 */}
      {!result && (
        <div className="recording-body">
          {permission === "denied" && (
            <div className="recording-error" role="alert">
              Windows 没有授予麦克风权限。请在「设置 → 隐私和安全性 → 麦克风」里允许桌面应用访问。
            </div>
          )}

          {!active && (
            <div className="recording-form">
              <label>
                <span>课程</span>
                {courses.length > 0 ? (
                  <input
                    list="recording-courses"
                    value={course}
                    onChange={(e) => setCourse(e.target.value)}
                    placeholder="选择或输入课程"
                  />
                ) : (
                  <input
                    value={course}
                    onChange={(e) => setCourse(e.target.value)}
                    placeholder="例如 AP Calculus"
                  />
                )}
                <datalist id="recording-courses">
                  {courses.map((c) => (
                    <option key={c} value={c} />
                  ))}
                </datalist>
              </label>
              <label>
                <span>课堂标题</span>
                <input
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                  placeholder="例如 Unit 3 Lecture"
                />
              </label>
              <label>
                <span>日期</span>
                <input
                  type="date"
                  value={date}
                  onChange={(e) => setDate(e.target.value)}
                />
              </label>
              <label>
                <span>麦克风</span>
                <select
                  value={device}
                  onChange={(e) => setDevice(e.target.value)}
                >
                  {devices.map((d) => (
                    <option key={d.id} value={d.id}>
                      {d.name}
                      {d.is_default ? "（默认）" : ""}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          )}

          <div className="recording-meter-block">
            <div className="meter-head">
              <span>{active ? "正在录音" : "输入电平"}</span>
              <span className="meter-clock">
                {active ? formatClock(status?.elapsed_seconds ?? 0) : "--:--"}
              </span>
            </div>
            <div className="meter" aria-hidden="true">
              <div className="meter-rms" style={{ width: `${rmsPercent}%` }} />
              <div className="meter-peak" style={{ width: `${peakPercent}%` }} />
            </div>
            <div className="meter-meta">
              {active ? (
                <>
                  <span>{status?.device_name ?? "—"}</span>
                  <span>
                    {status?.sample_rate ?? 0} Hz / {status?.channels ?? 0} ch
                  </span>
                  <span>
                    已写入{" "}
                    {formatClock(
                      (status?.written_frames ?? 0) /
                        Math.max(1, status?.sample_rate ?? 48000),
                    )}
                  </span>
                  {status?.overflowed && (
                    <span className="meter-warn">缓冲溢出，这段录音不完整</span>
                  )}
                </>
              ) : (
                <>
                  <span>
                    {devices.find((d) => d.id === device)?.name ?? "未选择设备"}
                  </span>
                  <span>格式由设备决定，不做降采样</span>
                </>
              )}
            </div>
          </div>

          <div className="recording-controls">
            {!active ? (
              <button
                className="record-start"
                disabled={busy || permission === "denied"}
                onClick={() => void start()}
              >
                <span className="record-dot" aria-hidden="true" />
                开始录音
              </button>
            ) : (
              <button className="record-stop" disabled={busy} onClick={() => void stop()}>
                停止并保存
              </button>
            )}
            <span className="recording-state">
              {STATE_LABEL[status?.state ?? "idle"] ?? status?.state}
            </span>
          </div>
        </div>
      )}
    </section>
  );
}
