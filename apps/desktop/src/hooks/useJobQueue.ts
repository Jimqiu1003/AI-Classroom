import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { providerLabel, type Provider } from "../lib/providers";
import type { Lesson, ProcessingSignal, Route } from "../types";

/** 队列状态、本地处理提示与处理进度轮询。 */
export function useJobQueue({
  cloudLessons,
  processingProfile,
  provider,
  model,
  route,
  view,
  lessonId,
  runningCount,
}: {
  cloudLessons: boolean;
  processingProfile: string;
  provider: Provider;
  model: string;
  route: Route;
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

  return {
    signal,
    queueStatus,
    setQueueStatus,
    localOffer,
    setLocalOffer,
    queueLesson,
  };
}
