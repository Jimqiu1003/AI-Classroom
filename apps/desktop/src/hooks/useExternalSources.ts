import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Asset, ExternalSources, Lesson } from "../types";

/** 外部原件核验：只有当前课堂的全部外部资料核验完成后才允许播放/预览。 */
export function useExternalSources(lesson: Lesson | undefined) {
  const externalIds = lesson?.assets.filter((asset) => asset.storage === "external").map((asset) => asset.id) ?? [];
  const externalLessonId = externalIds.length ? lesson?.id : undefined;
  const externalKey = externalIds.join("/");
  const [externalSources, setExternalSources] = useState<ExternalSources>({ key: "", outcomes: {} });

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

  return { sourceIssue };
}
