import React from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { formatClock } from "./RecordingPanel";

/**
 * 录音中关窗口时的拦截提示。
 *
 * 后端在 `CloseRequested` 时发现录音还在进行会 `prevent_close()` 并发出
 * `recording-close-blocked`。这个组件是那个事件的唯一消费者。
 *
 * # 为什么挂在 App 级而不是录音页
 *
 * 用户完全可能在录音时切到别的页面，那时录音页根本没挂载，收不到事件。
 * 挂在 App 级才能保证"无论在哪一页，关窗口都会被提醒"。
 *
 * # 「继续录像」之后为什么还能再关
 *
 * 后端只拦第一次。用户点了继续之后如果又去点关闭，那是有意为之，第二次放行。
 * 拦死的代价比放行大：窗口关不掉是更糟的故障，而音频即使在最坏情况下也还在
 * `.partial` 文件里，下次启动能恢复。
 */

type Blocked = {
  elapsed_seconds: number;
  course: string | null;
  title: string | null;
};

export function RecordingExitGuard() {
  const [blocked, setBlocked] = React.useState<Blocked | null>(null);
  const [busy, setBusy] = React.useState(false);
  const [note, setNote] = React.useState("");
  const [listenError, setListenError] = React.useState("");

  React.useEffect(() => {
    let alive = true;
    let stop: (() => void) | null = null;
    void listen<Blocked>("recording-close-blocked", (event) => {
      if (alive) setBlocked(event.payload);
    })
      .then((unlisten) => {
        // 组件在 await 期间卸载时，listen 的 promise 仍然会 resolve。
        if (alive) stop = unlisten;
        else unlisten();
      })
      // 监听挂不上就等于这个保护不存在。不能默认它成功了——那会让"关不掉窗口"
      // 变成没有任何解释的死锁。
      .catch((reason) => {
        if (alive) setListenError(String(reason));
      });
    return () => {
      alive = false;
      if (stop) stop();
    };
  }, []);

  // 监听挂不上时把话说清楚：这个保护现在不生效，用户需要自己留意别在录音时关窗口。
  if (listenError && !blocked) {
    return (
      <div className="exit-guard exit-guard-degraded" role="status">
        <div className="exit-guard-body">
          <p>
            录音的关窗口保护没有挂上（{listenError}）。录音过程中请不要关闭窗口。
          </p>
        </div>
      </div>
    );
  }

  if (!blocked) return null;

  async function stopAndExit() {
    setBusy(true);
    setNote("");
    try {
      // 先停：这一步会 finalize、校验文件、写好清单。之后窗口才是可以关的。
      await invoke("recording_stop");
    } catch (reason) {
      // 停止失败时**不退出**。此时音频还没收尾，走了就等于把它丢在 .partial 里。
      setNote(String(reason));
      setBusy(false);
      return;
    }
    try {
      await getCurrentWindow().destroy();
    } catch (reason) {
      setNote(String(reason));
      setBusy(false);
    }
  }

  return (
    <div className="exit-guard" role="alertdialog" aria-labelledby="exit-guard-title">
      <div className="exit-guard-body">
        <h2 id="exit-guard-title">正在录音，先停一下</h2>
        <p>
          {blocked.course ? `${blocked.course} · ` : ""}
          {blocked.title ?? "这节课"} 已经录了{" "}
          <strong>{formatClock(blocked.elapsed_seconds)}</strong>。
          现在关掉窗口会中断录音。
        </p>
        <p className="exit-guard-note">
          停止之后音频会先留在硬盘上，下次打开应用会提示你把它导入成一节课堂。
          再点一次窗口的关闭按钮会强制退出，录音同样会被保留。
        </p>
        {note && (
          <p className="exit-guard-error" role="alert">
            {note}
          </p>
        )}
      </div>
      <div className="exit-guard-actions">
        <button className="primary" disabled={busy} onClick={() => void stopAndExit()}>
          {busy ? "正在收尾…" : "停止录音并退出"}
        </button>
        <button disabled={busy} onClick={() => setBlocked(null)}>
          继续录音
        </button>
      </div>
    </div>
  );
}
