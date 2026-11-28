import React from "react";
import { invoke } from "@tauri-apps/api/core";
import { defaults, providerLabel, usageLabels, type Provider } from "./lib/providers";
import type { Route } from "./types";
import type { Preferences } from "./hooks/usePreferences";

/** 「云端 AI 与隐私」：提供商、模型、密钥、Go 用量与连接测试。 */
export function CloudSettings({
  prefs,
  busy,
  run,
  route,
  setCloud,
  refreshCloudAttempts,
}: {
  prefs: Preferences;
  busy: boolean;
  run: (fn: () => Promise<unknown>) => void;
  route: Route;
  setCloud: (value: boolean) => void;
  refreshCloudAttempts: () => void;
}) {
  const {
    provider,
    setProvider,
    model,
    setModel,
    cloudLessons,
    setCloudLessons,
    apiStatus,
    setApiStatus,
    keyStatus,
    setKeyStatus,
    goUsage,
    setGoUsage,
    goProtocol,
    setGoProtocol,
    reuseConsole,
    setReuseConsole,
    secret,
    setSecret,
  } = prefs;
  return (
    <div className="settings-group">
      <h3>云端 AI 与隐私</h3>
      <label>
        云端 API 服务
        <select
          value={provider}
          onChange={(e) => {
            const next = e.target.value as Provider;
            setProvider(next);
            setModel(
              localStorage.getItem("classroom.model." + next) ??
                defaults[next],
            );
            setSecret("");
            setApiStatus("");
            setGoUsage(null);
            localStorage.setItem("classroom.provider", next);
          }}
        >
          {(Object.keys(defaults) as Provider[]).map((p) => (
            <option key={p} value={p}>
              {providerLabel(p)}
            </option>
          ))}
        </select>
      </label>
      <label>
        模型 ID
        <input
          list={provider === "OpenCode Go" ? "go-models" : undefined}
          value={model}
          onChange={(e) => {
            setModel(e.target.value);
            setApiStatus("");
            localStorage.setItem(
              "classroom.model." + provider,
              e.target.value,
            );
          }}
        />
      </label>
      {provider === "OpenCode Go" && (
        <datalist id="go-models">
          <option value="deepseek-v4.1-flash" />
          <option value="deepseek-v4-pro" />
          <option value="gpt-6-luna" />
          <option value="kimi-k3" />
        </datalist>
      )}
      {provider === "OpenCode Go" && (
        <details>
          <summary>高级接口选项</summary>
          <label>
            模型接口
            <select
              value={goProtocol}
              onChange={(e) => {
                setGoProtocol(e.target.value);
                setApiStatus("");
                localStorage.setItem(
                  "classroom.goProtocol",
                  e.target.value,
                );
              }}
            >
              <option value="">自动（GPT 使用 Responses）</option>
              <option value="chat-completions">Chat Completions</option>
              <option value="responses">Responses</option>
            </select>
          </label>
        </details>
      )}
      <p role="status">
        {keyStatus === "saved"
          ? "本机已有已保存的 Key"
          : keyStatus === "legacy"
            ? "找到旧版保存的 OpenCode Key"
            : keyStatus === "missing"
              ? "当前服务尚未保存 Key"
              : keyStatus === "unavailable"
                ? "暂时无法读取 Windows 凭据状态"
                : ""}
      </p>
      {provider === "OpenCode Go" && keyStatus === "legacy" && (
        <label>
          <input
            type="checkbox"
            checked={reuseConsole}
            onChange={(e) => {
              setReuseConsole(e.target.checked);
              setGoUsage(null);
              setApiStatus("");
              localStorage.setItem(
                "classroom.goReuseConsole",
                String(e.target.checked),
              );
            }}
          />{" "}
          在 Go 中使用之前保存的 OpenCode Key
        </label>
      )}
      <label>
        <input
          type="checkbox"
          checked={cloudLessons}
          onChange={(e) => {
            setCloudLessons(e.target.checked);
            setCloud(e.target.checked);
            localStorage.setItem(
              "classroom.cloudLessons",
              String(e.target.checked),
            );
          }}
        />
        课堂整理与笔记使用云端模型
      </label>
      <label>
        {provider} API Key
        <input
          type="password"
          autoComplete="off"
          value={secret}
          onChange={(e) => setSecret(e.target.value)}
        />
      </label>
      <button
        disabled={!secret || busy}
        onClick={() =>
          run(async () => {
            await invoke("store_cloud_key", { key: secret, provider });
            setKeyStatus("saved");
            setGoUsage(null);
            setApiStatus(providerLabel(provider) + " 密钥已保存");
            setSecret("");
          })
        }
      >
        保存到 Windows 凭据管理器
      </button>
      {provider === "OpenCode Go" && (
        <>
          <button
            disabled={
              busy ||
              (keyStatus !== "saved" &&
                !(reuseConsole && keyStatus === "legacy"))
            }
            onClick={() =>
              run(async () => {
                setGoUsage(null);
                setApiStatus("");
                setGoUsage(
                  await invoke("check_go_usage", { reuseConsole }),
                );
                setApiStatus("Go 订阅已验证");
              })
            }
          >
            验证 Go 订阅并查看用量
          </button>
          {goUsage &&
            Object.entries(goUsage).map(([name, meter]) => (
              <p key={name}>
                {usageLabels[name]}已用 {meter.percent}%
                {meter.status === "rate-limited" ? " · 已达上限" : ""}
                {meter.resetsAt
                  ? " · " +
                    new Date(meter.resetsAt).toLocaleString() +
                    " 重置"
                  : ""}
              </p>
            ))}
        </>
      )}
      <button
        disabled={busy || !model.trim()}
        onClick={() =>
          run(async () => {
            setApiStatus("");
            const reply = await invoke<{ status?: string } | null>(
              "tutor",
              {
                context: "",
                question: "Reply OK.",
                cloud: true,
                route,
                attachment: null,
              },
            );
            setApiStatus(
              reply && typeof reply === "object"
                ? reply.status === "unsettled"
                  ? "上一次云端请求状态未定，已跳过测试。请先处理云端请求记录。"
                  : providerLabel(provider) + " · " + model + " 模型响应成功"
                : providerLabel(provider) + " · " + model + " 模型响应成功",
            );
            refreshCloudAttempts();
          })
        }
      >
        发送测试问题验证 API
      </button>
      <p>连接测试向所选服务发送「Reply OK.」，可能计入用量。</p>
      <p role="status">{apiStatus}</p>
      <p>
        云端模式可跳过 Ollama
        和本地语言模型下载。语音识别、说话人分离和音频复核仍使用本机模型。处理课件图片时请选择支持视觉输入的模型。
      </p>
    </div>
  );
}
