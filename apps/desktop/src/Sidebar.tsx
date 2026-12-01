import React from "react";

/** 左侧导航：导入入口、页面切换与处理中计数。 */
export function Sidebar({
  view,
  runningCount,
  navigate,
  pendingRecordings = 0,
}: {
  view: string;
  runningCount: number;
  navigate: (next: string) => void;
  /** 硬盘上有几段没导入的录音。有值时在"录音"旁边点一个标记。 */
  pendingRecordings?: number;
}) {
  return (
    <aside className="app-sidebar">
      <h1>课堂学习伴侣</h1>
      <button
        className="primary import-button"
        onClick={() => navigate("导入")}
      >
        导入课堂
      </button>
      <nav aria-label="应用导航">
        {["首页", "课程库", "课堂", "录音", "作业", "处理中心", "答疑"].map((v) => (
          <button
            key={v}
            aria-current={v === view ? "page" : undefined}
            onClick={() => navigate(v)}
          >
            {v}
            {v === "处理中心" && runningCount > 0
              ? " · " + runningCount
              : ""}
            {v === "录音" && pendingRecordings > 0 ? (
              <span className="nav-badge">{pendingRecordings}</span>
            ) : null}
          </button>
        ))}
      </nav>
      <button
        className="settings-entry"
        aria-current={view === "设置" ? "page" : undefined}
        onClick={() => navigate("设置")}
      >
        设置
      </button>
    </aside>
  );
}
