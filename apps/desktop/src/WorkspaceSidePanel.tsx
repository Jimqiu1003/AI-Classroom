import React from "react";
import type { Asset, Attachment, Lesson, Row, SourceRef } from "./types";
import { WorkspacePanel } from "./WorkspaceTools";
import { TutorPanel } from "./TutorPanel";
import { SourcePanel } from "./SourcePanel";
import type { TutorSession } from "./hooks/useTutorSession";
import type { Provider } from "./lib/providers";

/** 右侧面板：固定按钮 + 答疑表单或来源证据。 */
export function WorkspaceSidePanel({
  panel,
  compact,
  pinned,
  closePanel,
  setPinned,
  tutor,
  provider,
  model,
  cloudLessons,
  busy,
  run,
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
  panel: "来源" | "答疑" | null;
  compact: boolean;
  pinned: boolean;
  closePanel: () => void;
  setPinned: (value: boolean) => void;
  tutor: TutorSession;
  provider: Provider | "DashScope";
  model: string;
  cloudLessons: boolean;
  busy: boolean;
  run: (fn: () => Promise<unknown>) => void;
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
  if (!panel) return null;
  return (
    <WorkspacePanel
      compact={compact}
      title={panel === "来源" ? "来源证据" : "课堂答疑"}
      close={closePanel}
    >
      <button
        aria-pressed={pinned}
        onClick={() => setPinned(!pinned)}
      >
        {pinned ? "已固定" : "固定侧栏"}
      </button>
      {panel === "答疑" ? (
        <TutorPanel
          view="课堂"
          provider={provider}
          model={model}
          cloudLessons={cloudLessons}
          busy={busy}
          tutor={tutor}
          run={run}
        />
      ) : (
        <SourcePanel
          lesson={lesson}
          sourceAsset={sourceAsset}
          source={source}
          sourceRow={sourceRow}
          jump={jump}
          setAudioId={setAudioId}
          setTab={setTab}
          setSearch={setSearch}
          setPanel={setPanel}
          pageHeading={pageHeading}
          ask={ask}
        />
      )}
    </WorkspacePanel>
  );
}
