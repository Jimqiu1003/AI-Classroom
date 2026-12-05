import React, { useEffect, useState } from "react";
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
  return [
    <div className="settings-group" key="llm">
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
      {prefs.mode === null && (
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
      )}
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
    </div>,
    <SpeechSettings prefs={prefs} busy={busy} run={run} key="asr" />,
  ];
}


type SpeechProvider = "DashScope" | "Groq" | "DeepSeek" | "OpenAI";
type SpeechConnection = {
  id: string;
  provider: SpeechProvider;
  label: string;
  region?: string;
  workspace?: string;
  maskedKey: string;
};
type SpeechReply = {
  status: "PENDING" | "RUNNING" | "SUCCEEDED";
  taskId?: string;
  text?: string;
  usage?: { duration?: number; duration_ms?: number | null; total_tokens?: number | null };
};

const speechNames: Record<SpeechProvider, string> = {
  DashScope: "阿里云百炼", Groq: "Groq", DeepSeek: "DeepSeek", OpenAI: "OpenAI",
};
const speechModels: Record<SpeechProvider, string[]> = {
  DashScope: ["qwen-audio-3.1-asr-flash-filetrans", "paraformer-v2"],
  Groq: ["whisper-large-v3-turbo", "whisper-large-v3"],
  DeepSeek: ["deepseek-asr"],
  OpenAI: ["gpt-transcribe"],
};
const workspacePattern = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i;
const speechRequest = <T,>(request: object) => invoke<T>("speech_connection", { request });
const maskSpeechKey = (key: string) => key.length <= 12
  ? "*".repeat(key.length)
  : key.slice(0, 8) + "*".repeat(Math.min(key.length - 10, 18)) + key.slice(-2);

function SpeechSettings({ prefs, busy, run }: {
  prefs: Preferences;
  busy: boolean;
  run: (fn: () => Promise<unknown>) => void;
}) {
  const [connections, setConnections] = useState<SpeechConnection[]>([]);
  const [selectedId, setSelectedId] = useState(localStorage.getItem("classroom.speech.connection") ?? "");
  const [adding, setAdding] = useState(false);
  const [provider, setProvider] = useState<SpeechProvider>("DashScope");
  const [label, setLabel] = useState("");
  const [region, setRegion] = useState("cn-beijing");
  const [workspace, setWorkspace] = useState("");
  const [legacyWorkspace, setLegacyWorkspace] = useState(localStorage.getItem("classroom.dashscope.workspace") ?? "");
  const [key, setKey] = useState("");
  const [chosenModel, setChosenModel] = useState("");
  const [status, setStatus] = useState("");
  const [result, setResult] = useState<SpeechReply | null>(null);
  const selected = connections.find((connection) => connection.id === selectedId) ?? connections[0];
  const isLegacy = selected?.id.startsWith("legacy-");
  const selectedWorkspace = selected?.workspace ?? legacyWorkspace.trim();
  const models = selected ? speechModels[selected.provider].filter(
    (model) => model !== "paraformer-v2" || selected.region === "cn-beijing",
  ) : [];
  const model = models.includes(chosenModel) ? chosenModel : models[0];
  const taskKey = isLegacy
    ? `classroom.dashscope.task.${selected?.region}.${selectedWorkspace}.${model}`
    : `classroom.speech.task.${selected?.id}.${model}`;
  const taskId = selected?.provider === "DashScope" ? localStorage.getItem(taskKey) : null;

  useEffect(() => {
    let active = true;
    speechRequest<SpeechConnection[]>({ action: "list" })
      .then((items) => { if (active) setConnections(items); })
      .catch(() => { if (active) setStatus("暂时无法读取语音 API 连接"); });
    return () => { active = false; };
  }, []);

  function select(connection: SpeechConnection) {
    setSelectedId(connection.id);
    localStorage.setItem("classroom.speech.connection", connection.id);
    setChosenModel("");
    setResult(null);
    setStatus("");
  }

  function testSample(resume: boolean) {
    if (!selected || !model) return;
    if (!resume && !confirm(`用「${selected.label}」转写公开英文样音？本次测试可能计入用量。`)) return;
    run(async () => {
      setResult(null);
      const config = { action: "sample", id: selected.id, workspace: selectedWorkspace, model };
      let id = resume ? taskId : null;
      try {
        setStatus(id ? "正在查询结果" : "正在提交样音");
        let reply = await speechRequest<SpeechReply>({ ...config, taskId: id });
        if (!id && reply.taskId) {
          id = reply.taskId;
          localStorage.setItem(taskKey, id);
        }
        for (let attempt = 0; attempt < 12 && reply.status !== "SUCCEEDED" && id; attempt++) {
          setStatus("已提交，正在查询结果");
          await new Promise((resolve) => window.setTimeout(resolve, 2000));
          reply = await speechRequest<SpeechReply>({ ...config, taskId: id });
        }
        if (reply.status === "SUCCEEDED") {
          setResult(reply);
          setStatus("语音识别测试成功");
        } else {
          setStatus("任务仍在处理中，可以继续查询本次测试。");
        }
      } catch (error) {
        setStatus(id ? "查询未完成，可再次查询本次任务。" : "测试未完成，请查看错误或核对服务商用量。");
        throw error;
      }
    });
  }

  const canTest = !busy && !!selected && (selected.provider !== "DashScope" || workspacePattern.test(selectedWorkspace));

  return (
    <div className="settings-group speech-api-settings" id="speech-api-settings">
      <h3>语音识别 API</h3>
      <button disabled={busy} onClick={() => { setKey(""); setAdding(!adding); }}>
        {adding ? "取消添加" : "添加 API"}
      </button>
      {adding && (
        <>
          <label>服务商
            <select disabled={busy} value={provider} onChange={(event) => {
              setProvider(event.target.value as SpeechProvider);
              setKey("");
            }}>
              {Object.entries(speechNames).map(([id, name]) => <option key={id} value={id}>{name}</option>)}
            </select>
          </label>
          <label>连接名称
            <input disabled={busy} value={label} maxLength={80} onChange={(event) => setLabel(event.target.value)} />
          </label>
          {provider === "DashScope" && (
            <>
              <label>百炼地域
                <select disabled={busy} value={region} onChange={(event) => setRegion(event.target.value)}>
                  <option value="cn-beijing">华北 2（北京）</option>
                  <option value="ap-southeast-1">新加坡</option>
                </select>
              </label>
              <label>Workspace ID（业务空间 ID）
                <input disabled={busy} value={workspace} placeholder="ws- 或 llm- 开头"
                  onChange={(event) => setWorkspace(event.target.value)} />
              </label>
            </>
          )}
          <label>API Key
            <input type="password" autoComplete="off" disabled={busy} value={key}
              onChange={(event) => setKey(event.target.value)} />
          </label>
          {key.trim() && <p className="speech-api-key">API Key: <code>{maskSpeechKey(key.trim())}</code></p>}
          <button disabled={busy || !label.trim() || !key.trim() ||
              (provider === "DashScope" && !workspacePattern.test(workspace.trim()))}
            onClick={() => run(async () => {
              const connection = await speechRequest<SpeechConnection>({
                action: "add", provider, label, region, workspace: workspace.trim(), key,
              });
              setConnections((current) => [...current, connection]);
              select(connection);
              setKey("");
              setLabel("");
              setAdding(false);
              setStatus("API Key 已加密保存");
            })}>加密保存 API</button>
        </>
      )}
      {selected && (
        <>
          <label>已保存的 API
            <select className="speech-api-connections" disabled={busy} value={selected.id} onChange={(event) => {
              const connection = connections.find((item) => item.id === event.target.value);
              if (connection) select(connection);
            }}>
              {connections.map((item) => (
                <option value={item.id} key={item.id}>{speechNames[item.provider]} · {item.label}{item.maskedKey.endsWith("*") ? "" : ` · 尾号 ${item.maskedKey.slice(-2)}`}</option>
              ))}
            </select>
          </label>
          <p className="speech-api-key">API Key: <code>{selected.maskedKey}</code></p>
          {selected.workspace && <p>业务空间 {selected.workspace} · {selected.region === "cn-beijing" ? "北京" : "新加坡"}</p>}
          {isLegacy && (
            <label>原有百炼连接的 Workspace ID
              <input disabled={busy} value={legacyWorkspace} onChange={(event) => {
                setLegacyWorkspace(event.target.value);
                localStorage.setItem("classroom.dashscope.workspace", event.target.value);
                setResult(null);
              }} />
            </label>
          )}
          <label>语音识别模型
            <select disabled={busy} value={model} onChange={(event) => {
              setChosenModel(event.target.value);
              setResult(null);
              setStatus("");
            }}>
              {models.map((item) => <option key={item} value={item}>{item}</option>)}
            </select>
          </label>
          {selected.provider === "DashScope" && (
            <button disabled={!canTest} onClick={() => {
              if (!selected.region) return;
              prefs.selectClassroomConnection({
                provider: "DashScope", model: "qwen3.6-plus", asr_model: "qwen-audio-3.1-asr-flash-filetrans",
                connection: selected.id, region: selected.region, workspace: selectedWorkspace,
              });
              setStatus("已选为课堂云端连接");
            }}>
              {prefs.classroomRoute?.connection === selected.id &&
                prefs.classroomRoute.workspace === selectedWorkspace ? "更新课堂连接" : "用于课堂处理"}
            </button>
          )}
          <div className="speech-api-actions">
            <button disabled={!canTest} onClick={() => testSample(false)}>测试语音识别</button>
            {taskId && <button disabled={!canTest} onClick={() => testSample(true)}>查询上次测试</button>}
          </div>
        </>
      )}
      <p>测试使用公开英文样音，可能计入用量。完全云端模式只使用已选择并授权的百炼课堂连接。</p>
      <p role="status">{status}</p>
      {result?.text && <p>{result.text}</p>}
      {result?.usage?.total_tokens != null && <p>服务商报告用量 {result.usage.total_tokens} Token</p>}
      {result?.usage?.duration != null && <p>服务商报告音频时长 {result.usage.duration} 秒</p>}
      {result?.usage?.duration_ms != null && <p>服务商报告音频时长 {result.usage.duration_ms / 1000} 秒</p>}
    </div>
  );
}
