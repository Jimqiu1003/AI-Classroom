import React, { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

type ModelDefinition = { id: string; version: string; files: unknown[] };
type Candidate = { manifest: ModelDefinition; bytes: number };
type Job = {
  id: string; version: string; state: string; received: number; total: number;
  selected: boolean; detail?: string | null;
};
type Resources = {
  ram?: { total_mib: number; available_mib: number } | null;
  cpu_percent?: number | null;
  gpu: { total_mib: number; used_mib: number }[];
  automatic: boolean; pressure: boolean; full_active: boolean; starter_active: boolean;
  history: { time: number; action: string; removed?: number | null }[] | null;
};

const stateLabels: Record<string, string> = {
  queued: "排队中", running: "下载中", verified: "校验通过", paused: "已暂停", failed: "需要处理",
};
const actionLabels: Record<string, string> = {
  admission_paused: "自动推迟新任务", admission_resumed: "自动恢复接收任务",
  cache_pruned: "清理可重建缓存", cleanup_deferred: "等任务完成后再清理",
};
const size = (bytes: number) =>
  bytes < 1024 ** 2 ? bytes.toLocaleString() + " 字节" : bytes >= 1024 ** 3
    ? (bytes / 1024 ** 3).toFixed(2) + " GiB"
    : (bytes / 1024 ** 2).toFixed(1) + " MiB";

export function ModelCenter({
  modelStore,
}: {
  /** 来自 catalog：模型库位置，以及「模型还在课堂库内」时的迁移建议。 */
  modelStore?: { root?: string; message?: string | null };
} = {}) {
  const [open, setOpen] = useState(false);
  const [jobs, setJobs] = useState<Job[]>([]);
  const [resources, setResources] = useState<Resources | null>(null);
  const [candidate, setCandidate] = useState<Candidate | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const picker = useRef<HTMLButtonElement>(null);
  const selection = useRef<HTMLParagraphElement>(null);
  const inFlight = useRef(false);

  useEffect(() => {
    if (candidate) selection.current?.focus();
  }, [candidate]);

  useEffect(() => {
    if (!open) return;
    let active = true;
    let pending = false;
    const refresh = async () => {
      if (pending || inFlight.current) return;
      pending = true;
      try {
        const [updated, sample] = await Promise.all([
          invoke<Job[]>("model_jobs"), invoke<Resources>("resource_status"),
        ]);
        if (active) {
          setJobs(updated);
          setResources(sample);
        }
      } catch (failure) {
        if (active) setError(String(failure));
      } finally {
        pending = false;
      }
    };
    void refresh();
    const timer = window.setInterval(refresh, 3000);
    return () => { active = false; clearInterval(timer); };
  }, [open]);

  async function act(operation: () => Promise<void>, returnFocus = false) {
    if (inFlight.current) return;
    inFlight.current = true;
    const previous = document.activeElement;
    setBusy(true);
    setError("");
    try {
      await operation();
      setJobs(await invoke<Job[]>("model_jobs"));
    } catch (failure) {
      setError(String(failure));
    } finally {
      setBusy(false);
      inFlight.current = false;
      requestAnimationFrame(() => {
        if (returnFocus) picker.current?.focus();
        else if (document.activeElement === document.body && previous instanceof HTMLElement) previous.focus();
      });
    }
  }

  return (
    <details onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>模型和资源中心</summary>
      {modelStore?.message && (
        <section>
          <h4>模型库位置</h4>
          <p role="status">{modelStore.message}</p>
          {modelStore.root && (
            <p>
              <small>当前使用：<code>{modelStore.root}</code></small>
            </p>
          )}
        </section>
      )}
      <section>
        <h4>从清单安装模型</h4>
        <button ref={picker} type="button" aria-disabled={busy} onClick={() =>
          act(async () => {
            const picked = await invoke<Candidate | null>("inspect_model_manifest");
            if (picked) setCandidate(picked);
          })
        }>选择模型清单</button>
        {candidate && (
          <fieldset>
            <legend>确认下载</legend>
            <p tabIndex={-1} ref={selection}>
              {candidate.manifest.id} {candidate.manifest.version} · {size(candidate.bytes)}
            </p>
            <p>使用来自可信来源的清单。下载和校验完成后，可以选择启用这个版本。</p>
            <button type="button" aria-disabled={busy} onClick={() => act(async () => {
              await invoke("download_model", { definition: candidate.manifest });
              setCandidate(null);
              setNotice("模型已加入下载队列。");
            }, true)}>加入下载队列</button>
            <button type="button" disabled={busy} onClick={() => {
              setCandidate(null);
              requestAnimationFrame(() => picker.current?.focus());
            }}>取消</button>
          </fieldset>
        )}
        {jobs.map((job) => {
          const keys = { id: job.id, version: job.version };
          const label = job.id + " " + job.version;
          return (
            <article key={label}>
              <h5>{label}</h5>
              <p>{stateLabels[job.state] ?? job.state}{job.selected ? " · 正在使用此版本" : ""}</p>
              <progress aria-label={label + " 下载进度"} max={job.total} value={job.received} />
              <p>{size(job.received)} / {size(job.total)}</p>
              {job.detail && <p>{job.detail}</p>}
              <button type="button"
                aria-label={(job.selected ? "已启用 " : job.state === "verified" ? "启用 " : ["queued", "running"].includes(job.state) ? "暂停 " : "继续下载 ") + label}
                aria-disabled={busy || job.selected}
                onClick={() => {
                  if (job.selected) return;
                  void act(async () => {
                    if (job.state === "verified") {
                      await invoke("activate_model", keys);
                      setNotice("已启用 " + label + "。");
                    } else if (["queued", "running"].includes(job.state)) {
                      await invoke("pause_model_download", keys);
                      setNotice("下载将在安全写入点暂停。");
                    } else {
                      await invoke("resume_model_download", keys);
                      setNotice("已安排继续下载。");
                    }
                  });
                }}>
                {job.selected ? "已启用" : job.state === "verified" ? "启用此版本" : ["queued", "running"].includes(job.state) ? "暂停" : "继续下载"}
              </button>
            </article>
          );
        })}
      </section>
      <section>
        <h4>资源优化</h4>
        <p>自动优化已开启。系统内存紧张时延后启动新任务。</p>
        {resources && <dl>
          <dt>系统可用内存</dt>
          <dd>{resources.ram ? resources.ram.available_mib + " / " + resources.ram.total_mib + " MiB" : "不可用"}</dd>
          <dt>系统 CPU 使用率</dt><dd>{resources.cpu_percent == null ? "不可用" : resources.cpu_percent.toFixed(0) + "%"}</dd>
          <dt>显存使用量</dt>
          <dd>{resources.gpu.length ? resources.gpu.map((gpu) => gpu.used_mib + " / " + gpu.total_mib + " MiB").join("，") : "不可用"}</dd>
          <dt>任务状态</dt><dd>{resources.pressure ? "内存紧张 · 新任务等待" : resources.full_active || resources.starter_active ? "处理中" : "空闲"}</dd>
        </dl>}
        <button type="button" aria-disabled={busy} onClick={() => act(async () => {
          const result = await invoke<{ removed: number; deferred: boolean; recorded: boolean }>("optimize_resources");
          const message = result.deferred ? "正在处理或有任务等候，保留现有缓存。" : "已清理 " + result.removed + " 个可重建缓存条目。";
          setNotice(message + (result.recorded ? "" : "这次操作的记录写入失败。"));
          setResources(await invoke<Resources>("resource_status"));
        })}>一键优化</button>
        {resources && <details>
          <summary>优化记录</summary>
          {resources.history === null ? <p>优化记录不可读。</p> : resources.history.length === 0
            ? <p>暂无优化记录。</p>
            : <ul>{[...resources.history].reverse().map((entry, index) => (
              <li key={entry.time + "-" + index}>
                {new Date(entry.time * 1000).toLocaleString()} · {actionLabels[entry.action] ?? entry.action}
                {entry.removed == null ? "" : " · " + entry.removed + " 项"}
              </li>
            ))}</ul>}
        </details>}
      </section>
      <p role="status">{notice}</p>
      {error && <p role="alert">{error}</p>}
    </details>
  );
}
