import React from "react";
import { ModelCenter } from "./ModelCenter";
import type { Catalog } from "./types";
import type { Preferences } from "./hooks/usePreferences";
import type { SettingsState } from "./hooks/useSettingsData";

/** 「本地模型与运行环境」：处理配置与诊断明细。 */
export function EnvironmentSettings({
  data,
  prefs,
  settings,
}: {
  data: Catalog;
  prefs: Preferences;
  settings: SettingsState;
}) {
  const { checks, checkError, checkVersion, setCheckVersion } = settings;
  return (
    <div className="settings-group">
      <h3>本地模型与运行环境</h3>
      {prefs.mode === "cloud" ? (
        <p>全云端录音处理无需本地 AI 模型。课件渲染或切换到本地模式时再配置以下环境。</p>
      ) : (
        <p>打开模型和资源中心，按当前使用方式补齐组件。已有模型可选择原目录后重启。</p>
      )}
      <label>
        新任务的处理配置
        <select
          value={prefs.processingProfile}
          onChange={(event) => {
            prefs.setProcessingProfile(event.target.value);
            localStorage.setItem("classroom.processingProfile", event.target.value);
          }}
        >
          <option value="">跟随本机运行配置</option>
          <option value="starter">Starter · CPU 英语转录</option>
          <option value="qwen">Full · Qwen 完整流程</option>
          <option value="whisper">Full · Whisper 完整流程</option>
        </select>
      </label>
      <p>下次排队时使用此配置。Starter 只转录音频。</p>
      <ModelCenter modelStore={data.model_store} mode={prefs.mode ?? (prefs.cloudLessons ? "hybrid" : "local")}
        profile={prefs.processingProfile} onModelsChanged={() => setCheckVersion((version) => version + 1)} />
      <button onClick={() => setCheckVersion((v: number) => v + 1)}>
        重新检查模型与运行环境
      </button>
      {checkError && <p role="alert">{checkError}</p>}
      {!checks && !checkError && <p role="status">正在检查本机配置…</p>}
      {checks && (
        <>
          <p>
            {checks.models.every((m) => m.status === "found") &&
            Object.values(checks.packages).every(Boolean) &&
            checks.ollama !== false
              ? "已找到所需文件和依赖"
              : "需处理 · 补齐下方缺失项后重新检查"}
          </p>
          <details>
            <summary>查看模型与运行环境明细</summary>
            <h4>模型权重</h4>
            <p>{checks.modelDir}</p>
            {checks.models.map((model) => (
              <p key={model.name}>
                {model.name} · {model.detail}
              </p>
            ))}
            <h4>Python 运行依赖</h4>
            <p>{checks.python}</p>
            {Object.entries(checks.packages).map(([name, found]) => (
              <p key={name}>
                {name} · {found ? "已安装" : "缺少依赖"}
              </p>
            ))}
            {checks.ollama === null ? (
              <p>课堂整理使用云端模型</p>
            ) : (
              <p>
                Ollama ·{" "}
                {checks.ollama
                  ? "找到指定模型"
                  : "服务未运行或指定模型未下载"}
              </p>
            )}
          </details>
        </>
      )}
    </div>
  );
}
