import React from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import type { Asset, Attachment, Lesson, Row, SourceRef } from "./types";
import { reading } from "./lib/lesson";
import { formatTime as stamp } from "./WorkspaceTools";

/** 侧栏「来源证据」：原文、截图、回听与就地提问。 */
export function SourcePanel({
  lesson,
  sourceAsset,
  source,
  sourceRow,
  jump,
  setAudioId,
  setTab,
  setSearch,
  setPanel,
  pageHeading,
  ask,
}: {
  lesson: Lesson;
  sourceAsset: Asset | undefined;
  source: SourceRef;
  sourceRow: Row | undefined;
  jump: (asset: Asset, time: number, play?: boolean) => void;
  setAudioId: (value: string) => void;
  setTab: (value: "笔记" | "转录" | "资料") => void;
  setSearch: (value: string) => void;
  setPanel: (value: "来源" | "答疑" | null) => void;
  pageHeading: React.RefObject<HTMLHeadingElement | null>;
  ask: (text: string, image?: Attachment | null, draft?: string) => void;
}) {
  return sourceAsset && source && sourceRow ? (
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
  );
}
