import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { providerLabel } from "../lib/providers";
import type { Lesson, ProcessingSignal, Route } from "../types";

/** 队列状态、本地处理提示与处理进度轮询。 */
export function useJobQueue({
  cloudLessons,
  processingProfile,
  mode,
  route,
  onOpenSettings,
  view,
  lessonId,
  runningCount,
}: {
  cloudLessons: boolean;
  processingProfile: string;
  mode: "local" | "hybrid" | "cloud" | null;
  route: Route;
  onOpenSettings: () => void;
  view: string;
  lessonId: string | undefined;
  runningCount: number;
}) {
  const [signal, setSignal] = useState<ProcessingSignal>(null);
  const [queueStatus, setQueueStatus] = useState("");
  const [localOffer, setLocalOffer] = useState("");

  useEffect(() => {
    if (!runningCount) {
      setSignal(null);
      return;
    }
    let active = true;
    const poll = () =>
      invoke<ProcessingSignal>("processing_audio", { id: view === "课堂" ? lessonId ?? null : null })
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
  }, [runningCount, view, lessonId]);

  async function queueLesson(l: Pick<Lesson, "id" | "assets">, local = false) {
    const fullyCloud = mode === "cloud" && !local;
    const useCloud = fullyCloud || (cloudLessons && !local &&
      (mode === "hybrid" || processingProfile !== "starter"));
    const profile = fullyCloud ? "cloud"
      : mode === "hybrid" && processingProfile === "starter" && !local ? "qwen"
      : processingProfile || null;
    if (fullyCloud && route.provider !== "DashScope") {
      onOpenSettings();
      throw new Error("请先在「语音识别 API」中选择百炼连接，再点击「用于课堂处理」");
    }
    let approval: string | null = null;
    if (useCloud) {
      const preview = await invoke<{ approval: string; title: string; course: string; assets: string[]; uploadsAudio: boolean }>(
        "preview_cloud_lesson",
        { id: l.id, route, profile },
      );
      if (
        !confirm(
          `授权 ${providerLabel(route.provider)} / ${route.model}（使用你的 API 账户）处理「${preview.title}」？\n` +
            `课程：${preview.course}\n发送所列资料的转录、人工修订、提取结果、课件文字和渲染页面。\n` +
            (preview.uploadsAudio && route.provider === "DashScope"
              ? `整段录音会上传到 ${route.region === "cn-beijing" ? "北京" : "新加坡"} 百炼临时存储（有效期 48 小时），由 ${route.asr_model} 转写，可能计入用量。\n`
              : "原始音频保留在本机。\n") +
            preview.assets.join("\n"),
        )
      ) {
        setLocalOffer(l.id);
        return;
      }
      approval = preview.approval;
    }
    await invoke("enqueue", { id: l.id, route: useCloud ? route : null, approval, profile });
    setLocalOffer("");
  }

  return {
    signal,
    queueStatus,
    setQueueStatus,
    localOffer,
    setLocalOffer,
    queueLesson,
  };
}
