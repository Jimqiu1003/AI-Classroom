import React from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Catalog, Lesson } from "./types";
import { ContentSearch } from "./ContentSearch";

/** 课程库：筛选、排序、归档切换与按课程分组。 */
export function LibraryView({
  data,
  library,
  archived,
  setArchived,
  filter,
  setFilter,
  statusFilter,
  setStatusFilter,
  ascending,
  setAscending,
  run,
  lessonItem,
  onOpen,
}: {
  data: Catalog;
  library: Lesson[];
  archived: boolean;
  setArchived: (value: boolean) => void;
  filter: string;
  setFilter: (value: string) => void;
  statusFilter: string;
  setStatusFilter: (value: string) => void;
  ascending: boolean;
  setAscending: (value: boolean) => void;
  run: (fn: () => Promise<unknown>) => void;
  lessonItem: (l: Lesson, tools?: boolean) => React.ReactNode;
  onOpen: (id: string) => void;
}) {
  return (
    <>
      <h2>课程库</h2>
      <p className="page-lede">全部课堂按课程归档，可按状态和日期筛选。</p>
      <div className="inline-actions library-filters">
        <label>
          查找课堂
          <input
            type="search"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder="搜索课程、标题或日期"
          />
        </label>
        <label>
          处理状态
          <select
            value={statusFilter}
            onChange={(e) => setStatusFilter(e.target.value)}
          >
            {["全部", "待处理", "处理中", "完成", "失败"].map((v) => (
              <option key={v}>{v}</option>
            ))}
          </select>
        </label>
        <label>
          日期排序
          <select
            value={ascending ? "old" : "new"}
            onChange={(e) => setAscending(e.target.value === "old")}
          >
            <option value="new">最新在前</option>
            <option value="old">最早在前</option>
          </select>
        </label>
      </div>
      <div className="inline-actions">
        <button
          aria-pressed={!archived}
          onClick={() => setArchived(false)}
        >
          日常课堂
        </button>
        <button aria-pressed={archived} onClick={() => setArchived(true)}>
          已归档
        </button>
        <button
          onClick={() => {
            const name = prompt("课程名称");
            if (name) run(() => invoke("create_course", { name }));
          }}
        >
          新建课程
        </button>
      </div>
      {!archived && (
        <ContentSearch
          lessonTitle={(id) =>
            data.lessons.find((lesson) => lesson.id === id)?.title ?? id
          }
          onOpen={onOpen}
        />
      )}
      {!library.length && (
        <p>
          {archived ? "没有符合条件的归档课堂。" : "没有符合条件的课堂。"}
        </p>
      )}
      {[...new Set(library.map((l) => l.course))].map((courseName) => (
        <div key={courseName}>
          <h3>{courseName}</h3>
          {library
            .filter((l) => l.course === courseName)
            .map((l) => lessonItem(l, true))}
        </div>
      ))}
      {!archived &&
        !filter.trim() &&
        statusFilter === "全部" &&
        data.courses
          .filter((name) => !data.lessons.some((l) => l.course === name))
          .map((name) => <p key={name}>{name} · 尚无课堂</p>)}
    </>
  );
}
