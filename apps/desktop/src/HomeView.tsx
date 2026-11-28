import React from "react";
import type { Lesson } from "./types";
import { savedTab } from "./lib/lesson";

/** 首页：继续学习、正在处理与最近课堂。 */
export function HomeView({
  activeLessons,
  recent,
  running,
  navigate,
  pick,
  lessonItem,
}: {
  activeLessons: Lesson[];
  recent: Lesson | undefined;
  running: Lesson[];
  navigate: (next: string) => void;
  pick: (l: Lesson) => void;
  lessonItem: (l: Lesson) => React.ReactNode;
}) {
  return (
    <>
      <h2>{activeLessons.length ? "学习首页" : "开始第一节课堂"}</h2>
      {!activeLessons.length && (
        <>
          <p>选一段录音，可同时导入课件或板书。</p>
          <button className="primary" onClick={() => navigate("导入")}>
            导入课堂
          </button>
        </>
      )}
      {recent && (
        <div className="continue-study">
          <h3>继续学习</h3>
          <p>{recent.title}</p>
          <small>
            {recent.course} · {recent.date}
          </small>
          <button className="primary" onClick={() => pick(recent)}>
            继续{savedTab(recent.id)}
          </button>
        </div>
      )}
      {running.length > 0 && (
        <>
          <h3>正在处理</h3>
          {running.map((l) => lessonItem(l))}
        </>
      )}
      {activeLessons.length > 0 && (
        <>
          <h3>最近课堂</h3>
          {activeLessons.slice(0, 6).map((l) => lessonItem(l))}
        </>
      )}
    </>
  );
}
