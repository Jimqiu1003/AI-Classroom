import type { Lesson } from "../types";

/** 课程库的筛选与排序：归档、关键词、处理状态、日期方向。 */
export function filterLibrary(
  lessons: Lesson[],
  archived: boolean,
  filter: string,
  statusFilter: string,
  ascending: boolean,
) {
  return lessons
    .filter((l) => Boolean(l.archived_at) === archived)
    .filter((l) =>
      `${l.course} ${l.title} ${l.date}`
        .toLowerCase()
        .includes(filter.trim().toLowerCase()),
    )
    .filter(
      (l) =>
        statusFilter === "全部" ||
        (statusFilter === "处理中"
          ? l.queued
          : statusFilter === "完成"
            ? !l.queued && l.status === "完成"
            : statusFilter === "失败"
              ? l.status?.startsWith("处理暂停")
              : !l.queued &&
                l.status !== "完成" &&
                !l.status?.startsWith("处理暂停")),
    )
    .sort((a, b) => (ascending ? 1 : -1) * a.date.localeCompare(b.date));
}
