import React, { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type {
  Catalog,
  ModelChecks,
  RemovedLesson,
  StorageCandidate,
} from "../types";

/** 设置页的后台数据：已移除课堂、模型检查、数据目录切换。 */
export function useSettingsData({
  view,
  lessonCount,
  cloudLessons,
  processingProfile,
  setData,
  busy,
  setBusy,
  setError,
  storageOperation,
}: {
  view: string;
  lessonCount: number;
  cloudLessons: boolean;
  processingProfile: string;
  setData: (value: Catalog) => void;
  busy: boolean;
  setBusy: (value: boolean) => void;
  setError: (value: string) => void;
  storageOperation: React.MutableRefObject<boolean>;
}) {
  const [removed, setRemoved] = useState<RemovedLesson[]>([]);
  const removedSummary = React.useRef<HTMLElement>(null);
  const [storageCandidate, setStorageCandidate] = useState<StorageCandidate | null>(null);
  const [storageStatus, setStorageStatus] = useState("");
  const [checkVersion, setCheckVersion] = useState(0);
  const [checkError, setCheckError] = useState("");
  const [checks, setChecks] = useState<ModelChecks | null>(null);

  useEffect(() => {
    if (view !== "设置") return;
    let active = true;
    invoke<RemovedLesson[]>("removed_lessons").then(
      (entries) => { if (active) setRemoved(entries); },
      (error) => { if (active) setError(String(error)); },
    );
    return () => { active = false; };
  }, [view, lessonCount]);

  const storagePicker = React.useRef<HTMLButtonElement>(null);
  const storagePrompt = React.useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (storageCandidate) storagePrompt.current?.focus();
  }, [storageCandidate]);

  useEffect(() => {
    if (view !== "设置") return;
    let active = true;
    setChecks(null);
    setCheckError("");
    invoke<ModelChecks>("diagnostics", { cloud: cloudLessons, profile: processingProfile }).then(
      (value) => {
        if (active) setChecks(value);
      },
      (error) => {
        if (active) setCheckError(String(error));
      },
    );
    return () => {
      active = false;
    };
  }, [view, cloudLessons, processingProfile, checkVersion]);

  async function storageAction(operation: () => Promise<void>, refocus = false) {
    if (storageOperation.current) return;
    storageOperation.current = true;
    const trigger = document.activeElement;
    setBusy(true);
    setError("");
    try {
      await operation();
      setData(await invoke<Catalog>("catalog"));
    } catch (error) {
      setError(String(error));
    } finally {
      setBusy(false);
      storageOperation.current = false;
      requestAnimationFrame(() => {
        if (refocus) storagePicker.current?.focus();
        else if (document.activeElement === document.body && trigger instanceof HTMLElement) trigger.focus();
      });
    }
  }

  return {
    removed,
    setRemoved,
    removedSummary,
    storageCandidate,
    setStorageCandidate,
    storageStatus,
    setStorageStatus,
    storagePicker,
    storagePrompt,
    storageAction,
    checkVersion,
    setCheckVersion,
    checkError,
    checks,
  };
}

export type SettingsState = ReturnType<typeof useSettingsData>;
