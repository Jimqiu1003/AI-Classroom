import React from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Asset, Attachment, Catalog, Lesson } from "../types";
import { rows, savedTab } from "../lib/lesson";
import type { TutorSession } from "./useTutorSession";

/** App 的交互动作：导航、选中课堂、来源面板、答疑入口与导入。 */
export function useLessonActions({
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
  queueLesson,
  setData,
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
}: {
  view: string;
  selected: string;
  panel: "来源" | "答疑" | null;
  lesson: Lesson | undefined;
  cloudLessons: boolean;
  course: string;
  title: string;
  date: string;
  referenceOriginals: boolean;
  action: (fn: () => Promise<unknown>) => void;
  queueLesson: (l: Pick<Lesson, "id" | "assets">, local?: boolean) => Promise<void>;
  setData: (value: Catalog) => void;
  jump: (asset: Asset, time: number, play?: boolean) => void;
  tutor: TutorSession;
  player: React.RefObject<HTMLAudioElement | null>;
  panelLauncher: React.RefObject<HTMLElement | null>;
  editLauncher: React.RefObject<HTMLElement | null>;
  pageHeading: React.RefObject<HTMLHeadingElement | null>;
  returnView: React.RefObject<string>;
  select: (value: string) => void;
  setPanel: (value: "来源" | "答疑" | null) => void;
  setSource: (value: { asset: string; row: number } | null) => void;
  setView: (value: string) => void;
  setTab: (value: "笔记" | "转录" | "资料") => void;
  setAudioId: (value: string) => void;
  setPlayhead: (value: number) => void;
  setOriginal: (value: boolean) => void;
  setSearch: (value: string) => void;
  setEditing: (value: { key: string; value: string } | null) => void;
  setTitle: (value: string) => void;
  setReferenceOriginals: (value: boolean) => void;
}) {
  function navigate(next: string) {
    if (next !== "课堂") {
      setPanel(null);
      setSource(null);
      player.current?.pause();
    }
    if (next === "答疑") {
      tutor.setContext("");
      tutor.setAttachment(null);
      tutor.setAnswer("");
    }
    setView(next);
  }

  function closePanel() {
    setPanel(null);
    requestAnimationFrame(() => {
      if (panelLauncher.current?.isConnected) panelLauncher.current.focus();
      else pageHeading.current?.focus();
    });
  }

  function beginEditing(key: string, value: string, trigger: HTMLElement) {
    editLauncher.current = trigger;
    setEditing({ key, value });
  }

  function closeEditor() {
    setEditing(null);
    requestAnimationFrame(() => {
      if (editLauncher.current?.isConnected) editLauncher.current.focus();
      else pageHeading.current?.focus();
    });
  }

  function pick(l: Lesson) {
    if (view !== "课堂") returnView.current = view;
    if (l.id !== selected) {
      setAudioId("");
      setPlayhead(0);
      setTab(savedTab(l.id));
      setOriginal(false);
      setSearch("");
      setEditing(null);
      setPanel(null);
      setSource(null);
    }
    select(l.id);
    setView("课堂");
    tutor.setContext("");
    tutor.setAttachment(null);
    tutor.setAnswer("");
  }

  function showSource(l: Lesson, a: Asset, index: number) {
    const row = rows(l, a)[index];
    if (l.id !== lesson?.id || view !== "课堂") pick(l);
    if (!panel)
      panelLauncher.current = document.activeElement as HTMLElement | null;
    setSource({ asset: a.id, row: index });
    setPanel("来源");
    if (row?.start !== undefined && a.kind === "audio") jump(a, row.start);
    if (a.kind !== "audio") setTab("资料");
  }

  function edit(l: Lesson, key: string, value: string) {
    return invoke("revise", { id: l.id, key, value });
  }

  function ask(text: string, image: Attachment | null = null, draft = "") {
    tutor.setAttachment(image);
    tutor.setQuestion(draft);
    tutor.setContext(text);
    tutor.setAnswer("");
    tutor.setCloud(cloudLessons);
    if (view === "课堂") {
      if (!panel)
        panelLauncher.current = document.activeElement as HTMLElement | null;
      setPanel("答疑");
    } else {
      setView("答疑");
    }
  }

  function submitImport(process: boolean) {
    action(async () => {
      const imported = await invoke<string | null>("import_lesson", {
        id: null,
        course,
        title,
        date,
        reference: referenceOriginals,
      });
      if (imported) {
        const snapshot = await invoke<Catalog>("catalog");
        const saved = snapshot.lessons.find((l) => l.id === imported);
        setData(snapshot);
        if (saved) pick(saved);
        setTitle("");
        setReferenceOriginals(false);
        if (process && saved) await queueLesson(saved);
      }
    });
  }

  return {
    navigate,
    closePanel,
    beginEditing,
    closeEditor,
    showSource,
    edit,
    pick,
    ask,
    submitImport,
  };
}
