import React from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import type { Attachment, Asset, CopyStatus, Editing, Lesson, LessonTab, ProcessingSignal, SourceRef } from "./types";
import { lessonTabs, rows } from "./lib/lesson";
import { StatusDetails } from "./WorkspaceTools";
import { ManualTranscript } from "./ManualLessonTools";
import { LessonTools } from "./LessonLibrary";
import { Transcript } from "./Transcript";
import { NoteTab } from "./NoteTab";
import { AssetsTab } from "./AssetsTab";
import { WorkspaceSidePanel } from "./WorkspaceSidePanel";
import type { LessonActions } from "./StudyNotes";
import type { TutorSession } from "./hooks/useTutorSession";
import type { Provider } from "./lib/providers";

export type LessonWorkspaceProps = {
  lesson: Lesson | undefined;
  compact: boolean;
  panel: "来源" | "答疑" | null;
  pinned: boolean;
  tab: LessonTab;
  font: number;
  audio: Asset | undefined;
  audios: Asset[];
  player: React.RefObject<HTMLAudioElement | null>;
  playhead: number;
  busy: boolean;
  original: boolean;
  search: string;
  follow: boolean;
  editing: Editing;
  copyStatus: CopyStatus;
  signal: ProcessingSignal;
  source: SourceRef;
  returnView: string;
  pageHeading: React.RefObject<HTMLHeadingElement | null>;
  localOffer: string;
  focusedRow: number;
  sourceIssue: (asset: Asset) => string | null;
  lessonActions: LessonActions;
  tutor: TutorSession;
  provider: Provider | "DashScope";
  model: string;
  cloudLessons: boolean;
  navigate: (next: string) => void;
  queueLesson: (l: Pick<Lesson, "id" | "assets">, local?: boolean) => Promise<void>;
  run: (fn: () => Promise<unknown>) => void;
  edit: (l: Lesson, key: string, value: string) => Promise<unknown>;
  ask: (text: string, image?: Attachment | null, draft?: string) => void;
  showSource: (l: Lesson, a: Asset, index: number) => void;
  jump: (asset: Asset, time: number, play?: boolean) => void;
  seekReady: (asset: string) => void;
  beginEditing: (key: string, value: string, trigger: HTMLElement) => void;
  closeEditor: () => void;
  setTab: (value: LessonTab) => void;
  setPanel: (value: "来源" | "答疑" | null) => void;
  setPinned: (value: boolean) => void;
  setSearch: (value: string) => void;
  setOriginal: (value: boolean) => void;
  setFollow: (value: boolean) => void;
  setPlayhead: (value: number) => void;
  setAudioId: (value: string) => void;
  setEditing: (value: Editing) => void;
  closePanel: () => void;
};

/** 课堂页：标题、学习 tab、播放器与来源/答疑侧栏。 */
export function LessonWorkspace(props: LessonWorkspaceProps) {
  const {
    lesson,
    compact,
    panel,
    pinned,
    tab,
    audio,
    audios,
    player,
    playhead,
    busy,
    original,
    search,
    follow,
    editing,
    copyStatus,
    signal,
    source,
    returnView,
    pageHeading,
    localOffer,
    focusedRow,
    sourceIssue,
    lessonActions,
    tutor,
    provider,
    model,
    cloudLessons,
    navigate,
    queueLesson,
    run,
    edit,
    ask,
    showSource,
    jump,
    seekReady,
    beginEditing,
    closeEditor,
    setTab,
    setPanel,
    setPinned,
    setSearch,
    setOriginal,
    setFollow,
    setPlayhead,
    setAudioId,
    setEditing,
    font,
    closePanel,
  } = props;

  if (!lesson)
    return (
      <>
        <h2>我的课堂</h2>
        <button className="primary" onClick={() => navigate("导入")}>
          导入课堂
        </button>
      </>
    );

  const sourceAsset = lesson.assets.find((a) => a.id === source?.asset);
  const sourceRow =
    sourceAsset && source
      ? rows(lesson, sourceAsset)[source.row]
      : undefined;

  return (
    <div
      className={
        panel && !compact ? "workspace with-panel" : "workspace"
      }
    >
      <div className="workspace-content">
        <button
          className="link-button"
          onClick={() => navigate(returnView)}
        >
          返回{returnView}
        </button>
        <header className="lesson-header">
          <div>
            <small>
              {lesson.course} · {lesson.date}
              {lesson.archived_at ? " · 已归档" : ""}
            </small>
            <h2 ref={pageHeading} tabIndex={-1}>
              {lesson.title}
            </h2>
          </div>
          <LessonTools lesson={lesson} busy={busy} run={run} />
        </header>
        <p role="status">{lesson.status ?? "待处理"}</p>
        <div className="inline-actions">
          {!lesson.archived_at && (
            <>
              <button
                className="primary"
                disabled={busy || lesson.queued}
                onClick={() => run(() => queueLesson(lesson))}
              >
                {lesson.queued
                  ? "正在处理或排队"
                  : lesson.status?.startsWith("处理暂停")
                    ? "重试处理"
                    : "处理课堂"}
              </button>
              {localOffer === lesson.id && (
                <button
                  disabled={busy || lesson.queued}
                  onClick={() =>
                    run(() => queueLesson(lesson, true))
                  }
                >
                  改为本地处理
                </button>
              )}
              <button
                disabled={busy || lesson.queued}
                onClick={() =>
                  run(() => invoke("import_lesson", { ...lesson }))
                }
              >
                补充资料
              </button>
            </>
          )}
          <button onClick={() => ask("")}>课堂答疑</button>
        </div>
        {lesson.status !== "完成" && (
          <StatusDetails lesson={lesson} signal={signal} />
        )}
        <div className="study-toolbar">
          <div
            className="inline-actions lesson-tabs"
            role="group"
            aria-label="课堂学习页"
          >
            {lessonTabs.map((value) => (
              <button
                key={value}
                aria-pressed={tab === value}
                onClick={() => {
                  if (panel && !pinned) setPanel(null);
                  setTab(value);
                }}
              >
                {value}
              </button>
            ))}
          </div>
          {audio && (
            <div className="player">
              <label>
                录音
                <select
                  value={audio.id}
                  onChange={(e) => {
                    const target = audios.find(
                      (a) => a.id === e.target.value,
                    );
                    if (target) {
                      setSearch("");
                      setPlayhead(0);
                      jump(target, 0, false);
                    }
                  }}
                >
                  {audios.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name}
                    </option>
                  ))}
                </select>
              </label>
              <audio
                ref={player}
                key={lesson.id}
                aria-label={audio.name}
                controls
                preload="metadata"
                src={sourceIssue(audio) ? undefined : convertFileSrc(audio.path)}
                onLoadedMetadata={() => seekReady(audio.id)}
                onTimeUpdate={(e) =>
                  setPlayhead(e.currentTarget.currentTime)
                }
              />
              {sourceIssue(audio) && <p role="status">{sourceIssue(audio)}</p>}
            </div>
          )}
        </div>
        {tab === "笔记" && (
          <NoteTab
            lesson={lesson}
            busy={busy}
            font={font}
            copyStatus={copyStatus}
            actions={lessonActions}
            run={run}
          />
        )}
        {tab === "转录" && (
          audio ? (
            <>
              <Transcript
                lesson={lesson}
                asset={audio}
                original={original}
                search={search}
                focusedRow={focusedRow}
                font={font}
                follow={follow}
                editing={editing}
                busy={busy}
                setSearch={setSearch}
                setOriginal={setOriginal}
                setFollow={setFollow}
                setEditing={setEditing}
                beginEditing={beginEditing}
                closeEditor={closeEditor}
                showSource={showSource}
                ask={ask}
                run={run}
                edit={edit}
              />
              <ManualTranscript
                key={audio.id}
                segments={lesson.manual_transcripts?.[audio.id] ?? []}
                playhead={playhead}
                busy={busy}
                save={(segment, start, text, done) =>
                  run(async () => {
                    await invoke("save_manual_segment", { id: lesson.id, asset: audio.id, segment, start, text });
                    done();
                  })
                }
              />
            </>
          ) : <p>课堂暂无录音。</p>
        )}
        {tab === "资料" && (
          <AssetsTab
            lesson={lesson}
            audios={audios}
            sourceIssue={sourceIssue}
            showSource={showSource}
            jump={jump}
            setTab={setTab}
            run={run}
            edit={edit}
          />
        )}
      </div>
      <WorkspaceSidePanel
        panel={panel}
        compact={compact}
        pinned={pinned}
        closePanel={closePanel}
        setPinned={setPinned}
        tutor={tutor}
        provider={provider}
        model={model}
        cloudLessons={cloudLessons}
        busy={busy}
        run={run}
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
    </div>
  );
}
