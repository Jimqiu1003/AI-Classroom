import React from "react";
import { RecordingWaveform } from "./RecordingWaveform";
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

export function formatClock(seconds: number): string {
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

  // Split on purpose. The status/level call is cheap and runs four times a second
  // while recording; the recovery call reads a directory on disk and must not.
  //
  // The previous version issued both every tick and then decided not to *store*
  // the recovery result — the comment said "don't scan while recording", the code
  // scanned anyway and threw the answer away. Splitting makes the comment true.
  const refreshStatus = React.useCallback(async () => {
    try {
      setStatus(await invoke<Status>("recording_status"));
    } catch (reason) {
      setError(String(reason));
    }
  }, []);

  const refreshRecovery = React.useCallback(async () => {
    try {
      setRecoverable(await invoke<Recoverable[]>("recording_recoverable"));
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
    // Entering the page is one of the moments the recovery list can have changed,
    // because a crash happens while the page is closed.
    void refreshStatus();
    void refreshRecovery();
  }, [refreshStatus, refreshRecovery]);

  // While recording, only the level and the clock are polled.
  React.useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => void refreshStatus(), 200);
    return () => window.clearInterval(timer);
  }, [active, refreshStatus]);

  // Leaving the recording state is the other moment: a session that just ended may
  // have left something to recover, and nothing else will notice.
  const wasActive = React.useRef(false);
  React.useEffect(() => {
    if (wasActive.current && !active) void refreshRecovery();
    wasActive.current = active;
  }, [active, refreshRecovery]);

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
      await Promise.all([refreshStatus(), refreshRecovery()]);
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
      await refreshRecovery();
      const lessonId = await invoke<string>("recording_import", { sessionId });
      await Promise.all([refreshStatus(), refreshRecovery()]);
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
      // 删掉的如果正是结果卡上那一段，卡片必须跟着消失。否则界面继续显示
      // 「录音完成 02:20」，用户再点「创建课堂」会得到一个"文件不存在"的错误——
      // 而他刚刚看到的一切都表明那文件还在。
      if (result?.session_id === sessionId) setResult(null);
      await refreshRecovery();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  // First frame: `status` is null until the first poll returns. Treating that as
  // "not recording" made the form flash on screen and then disappear whenever the
  // app was already recording.
  const ready = status !== null;
  const level = status?.level ?? { peak: 0, rms: 0 };

  // "Have I heard anything at all this session" — a one-way latch, not a live
  // reading. A live indicator would flicker on every syllable gap; what the user
  // needs to know is whether the microphone works *at all*, and that answer only
  // gets more certain with time.
  const [heard, setHeard] = React.useState(false);
  React.useEffect(() => {
    if (!active) {
      setHeard(false);
      return;
    }
    if (!heard && level.peak > 0.02) setHeard(true);
  }, [level.peak, active, heard]);
  const silent =
    active && !heard && (status?.elapsed_seconds ?? 0) >= 3 && !status?.overflowed;

  const devicesEmpty = devices.length === 0;
  const canStart = !busy && permission !== "denied" && !devicesEmpty;
  // 标题留空会由后端生成 `课堂录音 <日期>`。用户不知道这件事，所以直接写出来。
  const effectiveTitle = title.trim() || `课堂录音 ${date}`;
  const selectedDevice = devices.find((d) => d.id === device);

  // 刚停止的那段录音同时满足"有结果卡"和"可恢复"。它在结果卡里已经说清楚了，
  // 再列进"未收尾"会让用户以为自己刚录的东西出了问题。
  const stranded = recoverable.filter(
    (item) => item.manifest.session_id !== result?.session_id,
  );

  // 丢弃是这里唯一不可逆的动作，所以要点两次，并且第二次叫「删除」。
  //
  // 不用原生 `confirm`：WebView2 的对话框标题是 `tauri.localhost 显示`，把内部
  // 主机名暴露给用户，而且它会阻塞整个应用。
  //
  // 也不用"点一次之后按钮变红、N 秒后复位"：那种状态有一个看不见的倒计时，
  // 用户不知道还剩几秒，而消除歧义的办法是**同时给出两个选择**，不是藏在同一个
  // 位置的第二次点击。
  const [discarding, setDiscarding] = React.useState<string | null>(null);
  function confirmDiscard(sessionId: string) {
    setDiscarding(null);
    void discard(sessionId);
  }

  /** 平平的一个「丢弃」，或者一对「删除 / 取消」。 */
  function discardControls(sessionId: string, quiet: boolean) {
    if (discarding !== sessionId) {
      return (
        <button
          className={quiet ? "quiet-danger" : ""}
          disabled={busy}
          onClick={() => setDiscarding(sessionId)}
        >
          丢弃
        </button>
      );
    }
    return (
      <span className="discard-confirm">
        <button
          className="danger"
          disabled={busy}
          onClick={() => confirmDiscard(sessionId)}
        >
          删除录音
        </button>
        <button disabled={busy} onClick={() => setDiscarding(null)}>
          取消
        </button>
      </span>
    );
  }

  return (
    <section className="recording-panel">
      <header className="recording-head">
        <h2>录音</h2>
        <p className="recording-sub">
          用电脑麦克风录下这节课。录完会建成一节课堂，之后照常处理。
        </p>
      </header>

      {error && (
        <div className="recording-error" role="alert">
          {error}
        </div>
      )}

      {/* 未收尾的录音是"上次没做完的事"，但它是低频的、可以延后的。
          以前它是一整块面板压在最上面，把「开始录音」挤到屏幕外；现在降级成
          一行提示，默认收起——今天要录的课比上次的残留更重要。 */}
      {stranded.length > 0 && !active && (
        <details className="recovery-notice">
          <summary>
            <span className="recovery-dot" aria-hidden="true" />
            有 {stranded.length} 段录音没有收尾
            <span className="recovery-hint">展开处理</span>
          </summary>
          <p className="recording-sub">
            录音过程中应用退出了。音频还在硬盘上，没有导入任何课堂。
            下面的时长是从文件头读出来的，不是清单里记的数。
          </p>
          {stranded.map((item) => {
            const m = item.manifest;
            const audio = item.audio;
            const salvageable = Boolean(audio && audio.frames > 0);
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
                  {!salvageable && (
                    <span className="recovery-reason">
                      {audio
                        ? "文件里没有音频，无法保存成课堂。"
                        : "读不出音频文件，只剩清单。可以丢弃这条记录。"}
                    </span>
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
                    disabled={busy || !salvageable}
                    onClick={() => void recoverAndSave(m.session_id)}
                    title={
                      salvageable
                        ? "先把文件整理成可导入状态，再建课堂"
                        : "文件里没有音频，无法保存"
                    }
                  >
                    恢复并保存
                  </button>
                  {discardControls(m.session_id, false)}
                </div>
              </div>
            );
          })}
        </details>
      )}

      {result && !active ? (
        /* 刚录完：这一屏只有一个问题——保存还是不要。 */
        <div
          className={`recording-result ${result.complete ? "" : "incomplete"}`}
        >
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
          {!result.complete && (
            <p className="recording-sub">
              不完整的录音仍然可以保存——已写入的部分是有效的，只是可能比实际短。
            </p>
          )}
          <div className="result-actions">
            <button
              className="primary"
              disabled={busy}
              onClick={() => void importLesson(result.session_id)}
            >
              创建课堂
            </button>
            <button disabled={busy} onClick={() => setResult(null)}>
              再录一段
            </button>
            <span className="result-discard">
              {discardControls(result.session_id, true)}
            </span>
          </div>
        </div>
      ) : (
        <div className="recording-body">
          {permission === "denied" && (
            <div className="recording-error" role="alert">
              Windows 没有授予麦克风权限。请在「设置 → 隐私和安全性 → 麦克风」里允许桌面应用访问，然后重新打开应用。
            </div>
          )}

          {!active && (
            <>
              <div className="recording-form">
                <label className="recording-field">
                  <span>课程</span>
                  <input
                    list={courses.length > 0 ? "recording-courses" : undefined}
                    value={course}
                    onChange={(e) => setCourse(e.target.value)}
                    placeholder={courses.length > 0 ? "选择或输入课程" : "例如 AP Calculus"}
                  />
                  {courses.length > 0 && (
                    <datalist id="recording-courses">
                      {courses.map((c) => (
                        <option key={c} value={c} />
                      ))}
                    </datalist>
                  )}
                </label>
                <label className="recording-field">
                  <span>课堂标题</span>
                  <input
                    value={title}
                    onChange={(e) => setTitle(e.target.value)}
                    placeholder="例如 Unit 3 Lecture"
                  />
                  <small className="field-hint">
                    留空就用「{effectiveTitle}」
                  </small>
                </label>
              </div>

              {/* 日期和麦克风多数时候不用改：日期默认今天，麦克风默认系统默认设备。
                  平铺成四个等宽字段会让"要点哪个"变成一道选择题。 */}
              <details className="recording-more">
                <summary>
                  更多设置
                  <span
                    className="recording-more-value"
                    title={`${date} · ${selectedDevice?.name ?? "未检测到麦克风"}`}
                  >
                    {date} · {selectedDevice?.name ?? "未检测到麦克风"}
                  </span>
                </summary>
                <div className="recording-form">
                  <label className="recording-field">
                    <span>日期</span>
                    <input
                      type="date"
                      value={date}
                      onChange={(e) => setDate(e.target.value)}
                    />
                  </label>
                  <label className="recording-field">
                    <span>麦克风</span>
                    {devicesEmpty ? (
                      <p className="field-hint field-hint-warn" role="status">
                        没有检测到麦克风。插上设备后重新打开应用。
                      </p>
                    ) : (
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
                    )}
                  </label>
                </div>
              </details>
            </>
          )}

          <div
            className={`recording-meter-block ${active ? "is-live" : "is-idle"}`}
          >
            <div className="meter-head">
              <div className="meter-title">
                <span className="meter-label">
                  {active ? "正在录音" : "麦克风"}
                </span>
                {/* 录音中表单是隐藏的，用户中途想确认"这节叫什么"就没有别的来源。
                    录 90 分钟时这不是小问题。 */}
                {active && (
                  <span className="meter-context">
                    {status?.course ?? course} · {status?.title ?? effectiveTitle}
                  </span>
                )}
              </div>
              {/* 待录时没有计时可看，`--:--` 只是噪音。 */}
              {active && (
                <span className="meter-clock">
                  {formatClock(status?.elapsed_seconds ?? 0)}
                </span>
              )}
            </div>
            {/* 波形只在录音中出现。待录时没有采集，画任何东西都是假的——
                一条 0% 的横条会被读成进度条，那正是要换掉的东西。 */}
            {active ? (
              <RecordingWaveform active height={110} />
            ) : (
              <p className="meter-idle-note">开始录音后这里显示实时波形。</p>
            )}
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
                <span>
                  {devicesEmpty
                    ? "没有可用的输入设备"
                    : `${selectedDevice?.name ?? "未选择设备"} · 波形由真实麦克风输入驱动，不做模拟`}
                </span>
              )}
            </div>
            {/* 一旦听到过声音就永久不再提示：这不是实时指示器，而是一次性确认。 */}
            {silent && (
              <p className="meter-caution" role="status">
                已经录了 {formatClock(status?.elapsed_seconds ?? 0)}，还没有检测到任何输入。
                检查麦克风是否静音或被其他应用占用。
              </p>
            )}
          </div>

          <div className="recording-controls">
            {!active ? (
              <button
                className="record-start"
                disabled={!canStart}
                onClick={() => void start()}
              >
                <span className="record-dot" aria-hidden="true" />
                开始录音
              </button>
            ) : (
              <button
                className="record-stop"
                disabled={busy}
                onClick={() => void stop()}
                aria-describedby="recording-clock"
              >
                <span className="record-square" aria-hidden="true" />
                停止并保存
              </button>
            )}
            <span
              className="recording-state"
              id="recording-clock"
              role="status"
              aria-live="polite"
            >
              {ready
                ? // 「待录」「录音中」「已完成」界面上已经说清了，再写一遍是噪音。
                  // 只有准备中、收尾中这类用户没发起、也看不出来的过渡态才值得说明。
                  ["idle", "recording", "completed"].includes(
                    status?.state ?? "idle",
                  )
                  ? ""
                  : (STATE_LABEL[status?.state ?? ""] ?? status?.state)
                : "正在读取设备…"}
            </span>
          </div>
        </div>
      )}
    </section>
  );
}