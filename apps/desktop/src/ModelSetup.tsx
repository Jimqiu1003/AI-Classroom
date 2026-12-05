import React, { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Mode = "local" | "hybrid" | "cloud";
type Plan = {
  items: { id: string; version: string; state: "available" | "verified" | "needed" | "damaged"; bytes: number }[];
  remaining: number;
  free_bytes: number | null;
  token_needed: boolean;
  ollama_needed: boolean;
  pending_folder: boolean;
};

const labels: Record<string, string> = {
  "Qwen3-ASR-1.7B": "语音转录 · Qwen3-ASR",
  "Qwen3-ForcedAligner-0.6B": "词级时间对齐 · Qwen3-ForcedAligner",
  "speaker-diarization-community-1": "说话人分离 · pyannote",
  "faster-whisper-large-v3": "语音转录 · Whisper Large V3",
  "faster-whisper-small.en": "英语语音转录 · Whisper Small",
};
const states = { available: "已找到", verified: "校验通过，待启用", needed: "待下载", damaged: "已安装的文件不完整" };

export function ModelSetup({
  mode, profile, jobState, active, pendingFolder, busy, act, size, onChange,
}: {
  mode: Mode; profile: string; jobState: string; active: boolean; pendingFolder: boolean; busy: boolean;
  act: (operation: () => Promise<void>) => Promise<void>;
  size: (amount: number) => string;
  onChange: () => void;
}) {
  const [plan, setPlan] = useState<Plan | null>(null);
  const [notice, setNotice] = useState("");
  const [problem, setProblem] = useState("");
  const [token, setToken] = useState("");
  const [refresh, setRefresh] = useState(0);

  useEffect(() => {
    setNotice("");
    setToken("");
    setPlan(null);
    setProblem("");
  }, [mode, profile]);

  useEffect(() => {
    if (mode === "cloud") return;
    let current = true;
    invoke<Plan>("model_setup", { mode, profile }).then(
      (value) => { if (current) { setPlan(value); setProblem(""); } },
      (error) => { if (current) setProblem(String(error)); },
    );
    return () => { current = false; };
  }, [mode, profile, jobState, refresh]);

  if (mode === "cloud") return <p>全云端模式不需要下载本地 AI 模型。</p>;

  const missing = plan?.items.some((item) => item.state === "needed") ?? false;
  const verified = plan?.items.some((item) => item.state === "verified") ?? false;
  const damaged = plan?.items.some((item) => item.state === "damaged") ?? false;
  const authorize = plan?.items.some((item) => item.state === "needed" &&
    item.id === "speaker-diarization-community-1") ?? false;
  const insufficient = plan != null && plan.free_bytes != null && plan.free_bytes < plan.remaining;
  const changingFolder = pendingFolder || plan?.pending_folder;
  const disabled = busy || changingFolder || active || damaged;

  return (
    <section aria-label="按处理方式安装模型">
      <h4>按处理方式安装模型</h4>
      {!plan && <p role={problem ? "alert" : "status"}>{problem || "正在检查本机模型…"}</p>}
      {plan && <>
        <ul>
          {plan.items.map((item) => (
            <li key={item.id}>{labels[item.id] ?? item.id} · {states[item.state]} · {size(item.bytes)}</li>
          ))}
        </ul>
        {missing && <p>
          预计还需下载 {size(plan.remaining)}。目标盘{plan.free_bytes == null ? "的剩余空间暂时无法读取" : "可用空间 " + size(plan.free_bytes)}。
        </p>}
        {insufficient && <p role="alert">目标磁盘空间不足，请释放空间或选择其他模型目录。</p>}
        {damaged && <p role="alert">请检查缺失的模型文件，或使用下方的模型清单安装其他版本。</p>}
        {changingFolder && <p role="status">重启应用后可向新位置下载。</p>}
        {authorize && (
          <details open={plan.token_needed}>
            <summary>{plan.token_needed ? "授权下载说话人分离模型" : "已安全保存 Hugging Face 令牌"}</summary>
            <p>登录 Hugging Face，在<a href="https://huggingface.co/pyannote/speaker-diarization-community-1" target="_blank" rel="noreferrer">模型页面</a>接受使用条款，然后填写有权读取此模型的令牌。</p>
            <form onSubmit={(event) => {
              event.preventDefault();
              void act(async () => {
                await invoke("save_model_download_token", { token });
                setToken("");
                setNotice("已保存到 Windows 凭据管理器。");
                setRefresh((value) => value + 1);
              });
            }}>
              <label>Hugging Face 只读令牌
                <input type="password" autoComplete="off" value={token} onChange={(event) => setToken(event.target.value)} />
              </label>
              <button type="submit" disabled={busy || !token.trim()}>保存下载令牌</button>
            </form>
          </details>
        )}
        {missing && <button type="button" disabled={disabled || insufficient || plan.token_needed} onClick={() => {
          if (!window.confirm("下载所选处理方式缺少的模型？预计还需 " + size(plan.remaining) + "。")) return;
          void act(async () => {
            const count = await invoke<number>("install_model_setup", { mode, profile });
            setNotice(count ? "已加入下载队列，可在下方暂停或继续。" : "这些组件已在队列中。");
            setRefresh((value) => value + 1);
          });
        }}>补齐所需模型</button>}
        {!missing && verified && <button type="button" disabled={disabled} onClick={() => {
          void act(async () => {
            await invoke("enable_model_setup", { mode, profile });
            setNotice("已启用所需语音模型。");
            setRefresh((value) => value + 1);
            onChange();
          });
        }}>启用已校验模型</button>}
        {!missing && !verified && !damaged && <p>本机已找到所需语音模型。可继续检查运行环境。</p>}
        {plan.ollama_needed && <OllamaDownload size={size} onChange={onChange} />}
        {problem && <p role="alert">{problem}</p>}
      </>}
      {notice && <p role="status">{notice}</p>}
    </section>
  );
}

function OllamaDownload({ size, onChange }: { size: (bytes: number) => string; onChange: () => void }) {
  const [info, setInfo] = useState<{ model: string; state: string } | null>(null);
  const [progress, setProgress] = useState<{ total: number | null; received: number | null } | null>(null);
  const [pulling, setPulling] = useState(false);
  const [problem, setProblem] = useState("");
  const [refresh, setRefresh] = useState(0);
  const status = () => invoke<NonNullable<typeof info>>("local_ollama_status");

  useEffect(() => {
    let current = true;
    void status().then(
      (value) => { if (current) { setInfo(value); setProblem(""); } },
      (error) => { if (current) setProblem(String(error)); },
    );
    return () => { current = false; };
  }, [refresh]);

  async function pull() {
    if (!info || !window.confirm("通过本机 Ollama 下载 " + info.model + "？下载量和位置由 Ollama 管理。")) return;
    setPulling(true);
    setProblem("");
    setProgress(null);
    let unsubscribe: (() => void) | undefined;
    try {
      unsubscribe = await listen<NonNullable<typeof progress>>("ollama-model-progress", (event) => setProgress(event.payload));
      await invoke("pull_local_ollama_model");
      setRefresh((value) => value + 1);
      onChange();
    } catch (error) {
      setProblem(String(error));
    } finally {
      unsubscribe?.();
      setPulling(false);
    }
  }

  return (
    <div>
      <h5>本地整理模型 · Ollama</h5>
      {info?.state === "available" && <p>{info.model} · 已找到</p>}
      {info?.state === "missing" && !pulling && (
        <button type="button" onClick={() => void pull()}>下载 {info.model}</button>
      )}
      {pulling && <p role="status">{progress?.total && progress.received != null
        ? "当前文件 " + size(progress.received) + " / " + size(progress.total)
        : "Ollama 正在准备或校验模型…"}</p>}
      {info?.state === "offline" && <p>请先<a href="https://ollama.com/download/windows" target="_blank" rel="noreferrer">安装并打开 Ollama</a>，再检查本地整理模型。</p>}
      {info?.state === "error" && <p>Ollama 已响应，但无法确认模型状态。</p>}
      {info?.state !== "available" && !pulling && <button type="button" onClick={() => setRefresh((value) => value + 1)}>检查 Ollama</button>}
      {problem && <p role="alert">{problem}</p>}
    </div>
  );
}
