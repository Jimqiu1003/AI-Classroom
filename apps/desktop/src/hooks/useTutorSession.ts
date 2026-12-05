import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { providerLabel, type Provider } from "../lib/providers";
import type { Attachment, CloudAttempt, Route } from "../types";

/** 答疑面板的状态：问题、答卷、云端尝试记录与未定结局。 */
export function useTutorSession({
  view,
  cloudLessons,
  provider,
  model,
  route,
  needsConnection,
}: {
  view: string;
  cloudLessons: boolean;
  provider: Provider | "DashScope";
  model: string;
  route: Route;
  needsConnection: boolean;
}) {
  const [cloud, setCloud] = useState(cloudLessons);
  const [unsettled, setUnsettled] = useState<CloudAttempt | null>(null);
  const [cloudAttempts, setCloudAttempts] = useState<CloudAttempt[]>([]);
  const [attemptNote, setAttemptNote] = useState("");
  const [attachment, setAttachment] = useState<Attachment | null>(null);
  const [context, setContext] = useState("");
  const [question, setQuestion] = useState("");
  const [answer, setAnswer] = useState("");
  const tutorSession = useRef(crypto.randomUUID());

  const refreshCloudAttempts = useCallback(() => {
    invoke<CloudAttempt[]>("cloud_attempts")
      .then(setCloudAttempts)
      .catch(() => setCloudAttempts([]));
  }, []);

  useEffect(() => {
    if (view === "答疑") refreshCloudAttempts();
  }, [view, refreshCloudAttempts]);

  useEffect(() => { setCloud(cloudLessons); }, [cloudLessons]);

  const questionBox = useRef<HTMLTextAreaElement | null>(null);

  /** One question send. Shared by the form and the unknown-attempt buttons so the
   * authorization prompt and the unsettled handling cannot drift apart. */
  const submitQuestion = async () => {
    if (cloud && needsConnection) throw new Error("请先在设置中选择百炼课堂连接");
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
    await invoke("abandon_attempt", { attemptId: id, decision: "abandoned" });
    refreshCloudAttempts();
    setUnsettled((current) => (current?.attempt_id === id ? null : current));
    setAttemptNote(
      again
        ? "已确认这条请求未执行。请核对问题框里的内容后再点「提问」：系统会新建一次尝试并把 retry_of 链回原记录，旧记录保留为「已放弃」。"
        : "已标记为不再重试，这条记录不会再自动发送。",
    );
    if (again) questionBox.current?.focus();
  }

  /** Accept a second charge for one attempt the provider billed but whose answer
   * was unusable. Nothing is resent by this call: it only lifts the block, and the
   * next run under the same inputs is allowed to spend again. */
  async function acceptRepeatCharge(entry: CloudAttempt) {
    const id = entry.attempt_id;
    if (!id) return;
    if (
      !confirm(
        "这次请求服务端已经完成并计费，但结果不可用。\n" +
          (entry.provider ?? "未知服务") +
          " · " +
          (entry.model ?? "未知模型") +
          " · " +
          entry.sent_at +
          "\n确认后允许再发送一次，会产生第二次费用。旧记录保留为「已确认」，不会被删除或改写。",
      )
    )
      return;
    setAttemptNote("");
    await invoke("abandon_attempt", { attemptId: id, decision: "acknowledged" });
    refreshCloudAttempts();
    setUnsettled((current) => (current?.attempt_id === id ? null : current));
    setAttemptNote(
      "已确认再花一次费用。重新处理或重新提问时会新建一次尝试，并把 retry_of 链回这条记录。",
    );
  }

  return {
    cloud,
    setCloud,
    unsettled,
    setUnsettled,
    cloudAttempts,
    attemptNote,
    setAttemptNote,
    attachment,
    setAttachment,
    context,
    setContext,
    question,
    setQuestion,
    answer,
    setAnswer,
    tutorSession,
    questionBox,
    refreshCloudAttempts,
    submitQuestion,
    decideAttempt,
    acceptRepeatCharge,
  };
}

export type TutorSession = ReturnType<typeof useTutorSession>;
