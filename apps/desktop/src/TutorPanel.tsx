import React from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { attemptReason, providerLabel, type Provider } from "./lib/providers";
import type { TutorSession } from "./hooks/useTutorSession";

/** 答疑表单：材料、问题、云端授权状态与未定尝试的处置。 */
export function TutorPanel({
  view,
  provider,
  model,
  cloudLessons,
  busy,
  tutor,
  run,
}: {
  view: string;
  provider: Provider | "DashScope";
  model: string;
  cloudLessons: boolean;
  busy: boolean;
  tutor: TutorSession;
  run: (fn: () => Promise<unknown>) => void;
}) {
  const {
    cloud,
    setCloud,
    unsettled,
    cloudAttempts,
    attemptNote,
    attachment,
    setAttachment,
    context,
    setContext,
    question,
    setQuestion,
    answer,
    setAnswer,
    questionBox,
    submitQuestion,
    decideAttempt,
    acceptRepeatCharge,
  } = tutor;
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        run(submitQuestion);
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
                {entry.state === "pending"
                  ? "进行中"
                  : entry.state === "failed"
                    ? "已结算，未重发"
                    : "状态未定"}{" "}
                ·{" "}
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
                      onClick={() => run(() => decideAttempt(entry, false))}
                    >
                      不再重试
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => run(() => decideAttempt(entry, true))}
                    >
                      确认未执行，请重新提问
                    </button>
                  </span>
                )}
                {entry.state === "failed" &&
                  entry.error_class === "result_unusable" &&
                  entry.attempt_id && (
                    <span className="inline-actions">
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => run(() => acceptRepeatCharge(entry))}
                      >
                        已知会再收费，允许重发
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
}
