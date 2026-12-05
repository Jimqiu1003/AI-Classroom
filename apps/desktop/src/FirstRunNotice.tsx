import React from "react";
import type { Preferences } from "./hooks/usePreferences";

export function ProcessingModes({ prefs, onOpenSettings }: {
  prefs: Preferences;
  onOpenSettings?: () => void;
}) {
  return (
    <section className="settings-group" id={onOpenSettings ? undefined : "processing-modes"}>
      <h3>{onOpenSettings ? "选择课堂处理方式" : "课堂处理方式"}</h3>
      <p>可以先录音、导入或浏览已有课堂，随时在设置中修改。</p>
      <label>
        新课堂使用
        <select value={prefs.mode ?? ""} onChange={(event) => {
          const value = event.target.value;
          if (value === "local" || value === "hybrid" || value === "cloud") prefs.selectMode(value);
        }}>
          {prefs.mode === null && <option value="" disabled>请选择</option>}
          <option value="local">全本地 · 配置齐备后可离线</option>
          <option value="hybrid">混合 · 本地转录，云端整理</option>
          <option value="cloud">全云端 · 无需下载本地 AI 模型</option>
        </select>
      </label>
      {prefs.mode === "local" && <p>打开设置中的「模型和资源中心」补齐语音模型，再检查 Ollama 和运行环境。</p>}
      {prefs.mode === "hybrid" && <p>在「模型和资源中心」补齐语音模型，再配置云端整理连接。</p>}
      {prefs.mode === "cloud" && (
        <p>{prefs.classroomRoute
          ? "已选择百炼课堂连接。发送前会显示资料范围并再次确认。"
          : "在语音识别 API 中添加百炼连接，然后点击「用于课堂处理」。录音和笔记仍保存在本机。"}</p>
      )}
      {onOpenSettings && <button onClick={onOpenSettings}>打开设置</button>}
    </section>
  );
}
