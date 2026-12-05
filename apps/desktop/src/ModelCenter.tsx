import React, { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ModelSetup } from "./ModelSetup";

type ModelDefinition = { id: string; version: string; files: unknown[] };
type Candidate = { manifest: ModelDefinition; bytes: number };
type Job = {
  id: string; version: string; state: string; received: number; total: number;
  selected: boolean; detail?: string | null;
};
type Identity = {
  id: string;
  role: string;
  state: "unknown" | "known" | "stale";
  revision: string | null;
  digest: string | null;
  files: number;
  bytes: number;
  computed_at: string | null;
  installed: boolean;
  note: string;
};
type MigrationPreview = {
  source: string;
  target: string;
  files: number;
  bytes: number;
  free_bytes: number | null;
  fits: boolean | null;
  can_migrate: boolean;
  blocked: string | null;
  entries: string[];
};
type MigrationReport = { copied: number; bytes: number; skipped: string[]; removed_source: boolean };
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
  mode,
  profile,
  onModelsChanged,
}: {
  /** 来自 catalog：模型库位置，以及「模型还在课堂库内」时的迁移建议。 */
  modelStore?: { root?: string; message?: string | null };
  mode: "local" | "hybrid" | "cloud";
  profile: string;
  onModelsChanged: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [jobs, setJobs] = useState<Job[]>([]);
  const [rates, setRates] = useState<Record<string, number>>({});
  const [identities, setIdentities] = useState<Identity[]>([]);
  const [measuring, setMeasuring] = useState("");
  const [migration, setMigration] = useState<MigrationPreview | null>(null);
  const [migrating, setMigrating] = useState(false);
  const [resources, setResources] = useState<Resources | null>(null);
  const [candidate, setCandidate] = useState<Candidate | null>(null);
  const [busy, setBusy] = useState(false);
  const [pendingFolder, setPendingFolder] = useState(false);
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
    let previous: { at: number; received: Map<string, number> } | undefined;
    const refresh = async () => {
      if (pending || inFlight.current) return;
      pending = true;
      try {
        const [updated, sample] = await Promise.all([
          invoke<Job[]>("model_jobs"), invoke<Resources>("resource_status"),
        ]);
        if (active) {
          const now = performance.now();
          const received = new Map(updated.map((job) => [job.id + " " + job.version, job.received]));
          const rates: Record<string, number> = {};
          if (previous && now > previous.at) {
            for (const [key, bytes] of received) {
              const old = previous.received.get(key);
              if (old != null && bytes > old) rates[key] = (bytes - old) * 1000 / (now - previous.at);
            }
          }
          previous = { at: now, received };
          setJobs(updated);
          setRates(rates);
          setResources(sample);
        }
        // Separate call: identity listing is cheap (one stat per model) but it is
        // not needed while a download is running, and a failure here must not take
        // the resource panel down with it.
        try {
          const measured = await invoke<Identity[]>("model_identities");
          if (active) setIdentities(measured);
        } catch {
          if (active) setIdentities([]);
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
      <section>
        <h4>模型库位置</h4>
        {modelStore?.message ? (
          <p role="status">{modelStore.message}</p>
        ) : (
          <p>模型放在课堂库之外的共享目录，所有课堂库共用一份。</p>
        )}
        {modelStore?.root && (
          <p>
            <small>当前使用：<code>{modelStore.root}</code></small>
          </p>
        )}
        <button type="button" disabled={busy} onClick={() => act(async () => {
          const folder = await invoke<string | null>("choose_model_store");
          if (folder) {
            setPendingFolder(true);
            setNotice(`已选择 ${folder}。重启应用后启用。`);
          }
        })}>选择共享模型目录</button>
        {!migration && (
          <button
            type="button"
            aria-disabled={busy}
            onClick={() =>
              act(async () => {
                const preview = await invoke<MigrationPreview>("preview_models_migration");
                if (!preview.can_migrate) {
                  setNotice(preview.blocked ?? "当前不需要搬迁。");
                  return;
                }
                setMigration(preview);
              })
            }
          >
            检查课堂库里的模型能否搬走
          </button>
        )}
        {migration && (
          <fieldset>
            <legend>确认搬迁</legend>
            {/* 数字来自后端实际遍历。14.5 GB 这种事该在点确认之前看到。 */}
            <p>
              {migration.files.toLocaleString()} 个文件 · {size(migration.bytes)}
            </p>
            <p>
              <small>
                从 <code>{migration.source}</code>
                <br />
                到 <code>{migration.target}</code>
              </small>
            </p>
            <p>
              <small>
                目标盘剩余{" "}
                {migration.free_bytes === null ? "未知" : size(migration.free_bytes)}
                {migration.fits === false && "（不够）"}
              </small>
            </p>
            <p>
              <small>
                复制后核对文件路径和大小。原目录会保留，确认新位置可用后再整理旧副本。
              </small>
            </p>
            <button
              type="button"
              aria-disabled={busy || migrating}
              onClick={() => {
                setMigrating(true);
                setNotice("");
                setError("");
                void act(async () => {
                  try {
                    const report = await invoke<MigrationReport>("migrate_models");
                    setNotice(
                      report.copied === 0
                        ? "没有可搬的模型。"
                        : `已搬 ${report.copied} 项 / ${size(report.bytes)}。` +
                            (report.removed_source
                              ? "旧目录已清理。"
                              : "原目录已保留。"),
                    );
                    setMigration(null);
                  } finally {
                    setMigrating(false);
                  }
                });
              }}
            >
              {migrating ? "正在搬迁…" : "开始搬迁"}
            </button>
            <button type="button" disabled={migrating} onClick={() => setMigration(null)}>
              取消
            </button>
          </fieldset>
        )}
      </section>
      <section>
        <h4>模型身份</h4>
        <p>
          阶段指纹记录每个阶段用的是哪个模型。模型身份由权重文件的内容算出来：
          同一个模型换了权重，已完成的阶段会重新计算，而不是沿用旧结果。
        </p>
        <table>
          <thead>
            <tr>
              <th scope="col">模型</th>
              <th scope="col">状态</th>
              <th scope="col">修订</th>
              <th scope="col">测量时间</th>
              <th scope="col">操作</th>
            </tr>
          </thead>
          <tbody>
            {identities.map((identity) => (
              <tr key={identity.id}>
                <td><code>{identity.id}</code></td>
                <td>
                  {identity.state === "known"
                    ? "已测量"
                    : identity.state === "stale"
                      ? "目录已变动"
                      : identity.installed
                        ? "未测量"
                        : "未安装"}
                </td>
                <td>{identity.revision ? <code>{identity.revision}</code> : "—"}</td>
                <td>{identity.computed_at ?? "—"}</td>
                <td>
                  {identity.installed && (
                    <button
                      type="button"
                      aria-disabled={busy || measuring !== ""}
                      onClick={() => {
                        setMeasuring(identity.id);
                        setNotice("");
                        setError("");
                        void act(async () => {
                          try {
                            const measured = await invoke<Identity>(
                              "measure_model_identity",
                              { id: identity.id },
                            );
                            setIdentities((current) =>
                              current.map((entry) =>
                                entry.id === identity.id
                                  ? {
                                      ...entry,
                                      state: "known",
                                      revision: measured.revision,
                                      digest: measured.digest,
                                      files: measured.files,
                                      bytes: measured.bytes,
                                      computed_at: measured.computed_at,
                                      note: "已测量。阶段指纹包含该模型的摘要。",
                                    }
                                  : entry,
                              ),
                            );
                            setNotice(
                              identity.id + " 已测量：" + measured.revision,
                            );
                          } finally {
                            setMeasuring("");
                          }
                        });
                      }}
                    >
                      {measuring === identity.id ? "正在测量…" : "测量身份"}
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        <p><small>
          {identities.find((identity) => identity.installed)?.note ??
            "没有已安装的模型可供测量。"}
        </small></p>
        {measuring && (
          <p role="status">
            正在读取 {measuring} 的全部权重文件以计算内容摘要。模型越大越慢，
            期间可以继续使用应用其他部分。
          </p>
        )}
      </section>
      {open && <ModelSetup mode={mode} profile={profile} jobState={jobs.map((job) =>
        [job.id, job.version, job.state, job.selected].join(":")).join(",")}
        active={jobs.some((job) => ["running", "queued"].includes(job.state))}
        pendingFolder={pendingFolder} busy={busy} act={act} size={size} onChange={onModelsChanged} />}
      <section>
        <h4>下载队列与版本</h4>
        <button ref={picker} type="button" disabled={busy || pendingFolder} onClick={() =>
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
              <p>{size(job.received)} / {size(job.total)}
                {job.state === "running" && rates[label] > 0 && " · " + size(Math.round(rates[label])) + "/秒"}
              </p>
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
                      onModelsChanged();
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
              {["paused", "failed"].includes(job.state) && (
                <button type="button" disabled={busy} onClick={() => {
                  if (!confirm(`清除「${label}」未完成的下载？以后可以重新下载。`)) return;
                  void act(async () => {
                    await invoke("discard_model_download", keys);
                    setNotice("未完成的下载已清除。");
                  });
                }}>清除未完成下载</button>
              )}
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
