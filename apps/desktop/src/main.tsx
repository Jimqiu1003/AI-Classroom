import React, { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "./style.css";
import type {
  Asset,
  CopyStatus,
  Editing,
  Lesson,
  LessonTab,
  SourceRef,
} from "./types";
import { rows, savedTab } from "./lib/lesson";
import { filterLibrary } from "./lib/filters";
import { usePreferences } from "./hooks/usePreferences";
import { invoke } from "@tauri-apps/api/core";
import { useCatalogData } from "./hooks/useCatalogData";
import { useJobQueue } from "./hooks/useJobQueue";
import { useExternalSources } from "./hooks/useExternalSources";
import { useAudioPlayer } from "./hooks/useAudioPlayer";
import { useTutorSession } from "./hooks/useTutorSession";
import { useSettingsData } from "./hooks/useSettingsData";
import { RecordingExitGuard } from "./RecordingExitGuard";
import { useLessonActions } from "./hooks/useLessonActions";
import { Sidebar } from "./Sidebar";
import { RecordingPanel } from "./RecordingPanel";
import { HomeView } from "./HomeView";
import { LibraryView } from "./LibraryView";
import { ProcessingCenter } from "./ProcessingCenter";
import { ImportView } from "./ImportView";
import { HomeworkView } from "./HomeworkView";
import { LessonWorkspace } from "./LessonWorkspace";
import { LessonItem } from "./LessonLibrary";
import { TutorPanel } from "./TutorPanel";
import { SettingsView } from "./SettingsView";
import { ProcessingModes } from "./FirstRunNotice";
import type { LessonActions } from "./StudyNotes";

function App() {
  const prefs = usePreferences();
  const { provider, model, compact, font, processingProfile, mode } = prefs;
  const cloudLessons = mode === null ? prefs.cloudLessons : mode !== "local";
  const route = {
    provider,
    model: model.trim(),
    protocol: provider === "OpenCode Go" && prefs.goProtocol ? prefs.goProtocol : undefined,
    reuse_console: provider === "OpenCode Go" && prefs.reuseConsole,
  };
  const classroomRoute = cloudLessons ? prefs.classroomRoute ?? route : route;
  const catalog = useCatalogData();
  const { data, pending, busy, error, setError, action } = catalog;

  const [selected, select] = useState(
    localStorage.getItem("classroom.recent") ?? "",
  );
  const [view, setView] = useState("首页");
  // 硬盘上有几段没导入的录音。启动时查一次，之后不管——录音页自己会刷新。
  const [pendingRecordings, setPendingRecordings] = useState(0);
  React.useEffect(() => {
    invoke<unknown[]>("recording_recoverable")
      .then((list: unknown[]) => setPendingRecordings(list.length))
      .catch(() => setPendingRecordings(0));
  }, [view]);
  const [filter, setFilter] = useState("");
  const [course, setCourse] = useState("AP Calculus"),
    [title, setTitle] = useState(""),
    [date, setDate] = useState(new Date().toLocaleDateString("sv-SE"));
  const [tab, setTab] = useState<LessonTab>(() => savedTab(selected));
  const [archived, setArchived] = useState(false);
  const [statusFilter, setStatusFilter] = useState("全部");
  const [ascending, setAscending] = useState(false);
  const [search, setSearch] = useState("");
  const [follow, setFollow] = useState(false);
  const [original, setOriginal] = useState(false);
  const [editing, setEditing] = useState<Editing>(null);
  const [source, setSource] = useState<SourceRef>(null);
  const [panel, setPanel] = useState<"来源" | "答疑" | null>(null);
  const [pinned, setPinned] = useState(false);
  const [copyStatus, setCopyStatus] = useState<CopyStatus>(null);
  const [referenceOriginals, setReferenceOriginals] = useState(false);
  const panelLauncher = React.useRef<HTMLElement | null>(null);
  const editLauncher = React.useRef<HTMLElement | null>(null);
  const pageHeading = React.useRef<HTMLHeadingElement>(null);
  const mainArea = React.useRef<HTMLElement>(null);
  const returnView = React.useRef("课程库");
  const positions = React.useRef<Record<string, number>>({});

  const activeLessons = data.lessons.filter((l) => !l.archived_at);
  const recent = activeLessons.find(
    (l) => l.id === localStorage.getItem("classroom.recent"),
  );
  const lesson =
    data.lessons.find((l) => l.id === selected) ?? activeLessons[0];
  const audios = lesson?.assets.filter((a) => a.kind === "audio") ?? [];
  const playerState = useAudioPlayer(audios, setError);
  const {
    audio,
    setAudioId,
    playhead,
    setPlayhead,
    player,
    seekReady,
    jump,
  } = playerState;
  const { sourceIssue } = useExternalSources(lesson);
  const scrollKey =
    view === "课堂" && lesson ? `lesson.${lesson.id}.${tab}` : view;
  const running = activeLessons.filter((l) => l.queued);
  const waiting = activeLessons.filter((l) => !l.queued && l.status !== "完成");
  const finished = activeLessons.filter(
    (l) => !l.queued && l.status === "完成",
  );
  const library = filterLibrary(
    data.lessons,
    archived,
    filter,
    statusFilter,
    ascending,
  );
  const focusedRow = audio
    ? rows(lesson!, audio).findIndex(
        (r) =>
          r.start !== undefined &&
          playhead >= r.start &&
          playhead < (r.end ?? r.start),
      )
    : -1;

  const queue = useJobQueue({
    cloudLessons,
    processingProfile,
    mode,
    route: classroomRoute,
    onOpenSettings: () => setView("设置"),
    view,
    lessonId: lesson?.id,
    runningCount: running.length,
  });
  const tutor = useTutorSession({
    view, cloudLessons, provider: classroomRoute.provider,
    model: classroomRoute.model, route: classroomRoute,
    needsConnection: mode === "cloud" && !prefs.classroomRoute,
  });
  const settings = useSettingsData({
    view,
    lessonCount: data.lessons.length,
    cloudLessons,
    processingProfile: mode === "cloud" ? "cloud" : prefs.processingProfile,
    setData: catalog.setData,
    busy,
    setBusy: catalog.setBusy,
    setError,
    storageOperation: catalog.storageOperation,
  });

  const { navigate, closePanel, beginEditing, closeEditor, showSource, edit, pick, ask, submitImport } =
    useLessonActions({
      view,
      selected,
      panel,
      lesson,
      cloudLessons,
      course,
      title,
      date,
      referenceOriginals,
      action,
      queueLesson: queue.queueLesson,
      setData: catalog.setData,
      jump,
      tutor,
      player,
      panelLauncher,
      editLauncher,
      pageHeading,
      returnView,
      select,
      setPanel,
      setSource,
      setView,
      setTab,
      setAudioId,
      setPlayhead,
      setOriginal,
      setSearch,
      setEditing,
      setTitle,
      setReferenceOriginals,
    });

  React.useLayoutEffect(() => {
    const area = mainArea.current;
    if (area)
      area.scrollTop =
        positions.current[scrollKey] ??
        (view === "课堂"
          ? Number(localStorage.getItem("classroom.scroll." + scrollKey)) || 0
          : 0);
  }, [scrollKey]);
  useEffect(() => {
    if (view !== "课堂" || !lesson) return;
    if (!lesson.archived_at)
      localStorage.setItem("classroom.recent", lesson.id);
    localStorage.setItem("classroom.tab." + lesson.id, tab);
  }, [view, lesson?.id, lesson?.archived_at, tab]);
  useEffect(() => {
    if (
      !follow ||
      view !== "课堂" ||
      tab !== "转录" ||
      !audio ||
      focusedRow < 0
    )
      return;
    document
      .getElementById(audio.id + "-" + focusedRow)
      ?.scrollIntoView({ block: "nearest" });
  }, [follow, view, tab, audio?.id, focusedRow]);

  const lessonActions: LessonActions = {
    ask,
    run: action,
    edit,
    showSource,
    onCopied: (lessonId, message) => setCopyStatus({ lesson: lessonId, message }),
  };

  const lessonItem = (l: Lesson, tools = false) => (
    <LessonItem
      key={l.id}
      lesson={l}
      tools={tools}
      pick={pick}
      busy={busy}
      run={action}
    />
  );

  return (
    <main className="app-shell">
      <Sidebar
        view={view}
        runningCount={running.length}
        navigate={navigate}
      />
      <section
        className="app-main"
        ref={mainArea}
        aria-label="当前页面"
        onScroll={(e) => {
          const top = e.currentTarget.scrollTop;
          positions.current[scrollKey] = top;
          if (view === "课堂")
            localStorage.setItem("classroom.scroll." + scrollKey, String(top));
        }}
      >
        <div role="alert">{error}</div>
        <RecordingExitGuard />
        {view === "首页" && data.lessons.length === 0 &&
          <ProcessingModes prefs={prefs} onOpenSettings={() => setView("设置")} />}
        {view === "首页" && (
          <HomeView
            activeLessons={activeLessons}
            recent={recent}
            running={running}
            navigate={navigate}
            pick={pick}
            lessonItem={lessonItem}
          />
        )}
        {view === "录音" && (
        <RecordingPanel
          courses={[...new Set((data.lessons ?? []).map((l) => l.course).filter(Boolean))] as string[]}
          onCreated={(id) => {
            // 目录靠 hooks/useCatalogData 的轮询刷新（导入会改 revision），
            // 这里只负责把人带到那节课。
            select(id);
            setView("课堂");
          }}
        />
      )}
      {view === "课程库" && (
          <LibraryView
            data={data}
            library={library}
            archived={archived}
            setArchived={setArchived}
            filter={filter}
            setFilter={setFilter}
            statusFilter={statusFilter}
            setStatusFilter={setStatusFilter}
            ascending={ascending}
            setAscending={setAscending}
            run={action}
            lessonItem={lessonItem}
            onOpen={(id) => select(id)}
          />
        )}
        {view === "处理中心" && (
          <ProcessingCenter
            queueStatus={queue.queueStatus}
            setQueueStatus={queue.setQueueStatus}
            running={running}
            waiting={waiting}
            finished={finished}
            lessonItem={lessonItem}
            busy={busy}
            run={action}
            queueLesson={queue.queueLesson}
            localOffer={queue.localOffer}
            signal={queue.signal}
          />
        )}
        {view === "导入" && (
          <ImportView
            course={course}
            setCourse={setCourse}
            title={title}
            setTitle={setTitle}
            date={date}
            setDate={setDate}
            referenceOriginals={referenceOriginals}
            setReferenceOriginals={setReferenceOriginals}
            pending={pending}
            data={data}
            busy={busy}
            submit={submitImport}
          />
        )}
        {view === "课堂" && (
          <LessonWorkspace
            lesson={lesson}
            compact={compact}
            panel={panel}
            pinned={pinned}
            tab={tab}
            font={font}
            audio={audio}
            audios={audios}
            player={player}
            playhead={playhead}
            busy={busy}
            original={original}
            search={search}
            follow={follow}
            editing={editing}
            copyStatus={copyStatus}
            signal={queue.signal}
            source={source}
            returnView={returnView.current}
            pageHeading={pageHeading}
            localOffer={queue.localOffer}
            focusedRow={focusedRow}
            sourceIssue={sourceIssue}
            lessonActions={lessonActions}
            tutor={tutor}
            provider={classroomRoute.provider}
            model={classroomRoute.model}
            cloudLessons={cloudLessons}
            navigate={navigate}
            queueLesson={queue.queueLesson}
            run={action}
            edit={edit}
            ask={ask}
            showSource={showSource}
            jump={jump}
            seekReady={seekReady}
            beginEditing={beginEditing}
            closeEditor={closeEditor}
            setTab={setTab}
            setPanel={setPanel}
            setPinned={setPinned}
            setSearch={setSearch}
            setOriginal={setOriginal}
            setFollow={setFollow}
            setPlayhead={setPlayhead}
            setAudioId={setAudioId}
            setEditing={setEditing}
            closePanel={closePanel}
          />
        )}
        {view === "作业" && (
          <HomeworkView lessons={data.lessons} actions={lessonActions} />
        )}
        {view === "答疑" && (
          <TutorPanel
            view={view}
            provider={classroomRoute.provider}
            model={classroomRoute.model}
            cloudLessons={cloudLessons}
            busy={busy}
            tutor={tutor}
            run={action}
          />
        )}
        {view === "设置" && (
          <SettingsView
            prefs={prefs}
            settings={settings}
            data={data}
            busy={busy}
            run={action}
            route={route}
            setCloud={tutor.setCloud}
            refreshCloudAttempts={tutor.refreshCloudAttempts}
          />
        )}
      </section>
    </main>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
