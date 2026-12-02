import React, { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { ModelChecks } from "./types";

/** 安装多少体积、缺什么，都写清楚——用户要判断的是「现在要不要下载十几 GB」。 */
const RUNTIME_SIZE = "约 5.5 GB";
const MODEL_SIZE = "约 9 GB";

function missing(checks: ModelChecks): string[] {
  const gaps: string[] = [];
  const absent = checks.models.filter((model) => model.status !== "found");
  if (absent.length) gaps.push(`模型权重 ${absent.length} 项未就绪（${absent.map((m) => m.name).join("、")}）`);
  const packages = Object.entries(checks.packages).filter(([, found]) => !found);
  if (packages.length) gaps.push(`Python 运行依赖 ${packages.length} 项未安装（${packages.map(([name]) => name).join("、")}）`);
  if (checks.ollama === false) gaps.push("本地整理模型未就绪（Ollama 未运行或模型未下载）");
  return gaps;
}

/**
 * 首次启动的环境提示。
 *
 * 装完包不等于能干活：AI 推理运行时与模型权重不在安装包里（十几 GB，不能塞进
 * setup）。所以这里不假装一切正常，也不弹阻塞式向导——只在顶部说明缺什么、
 * 有多大，并把人带到已有的「设置 → 本地模型与运行环境」。缺依赖时应用本身
 * 仍然可用：录音、导入、看已有课堂都不受影响。
 */
export function FirstRunNotice({ onOpenSettings }: { onOpenSettings: () => void }) {
  const [checks, setChecks] = useState<ModelChecks | null>(null);
  const [failure, setFailure] = useState("");
  const [collapsed, setCollapsed] = useState(false);

  useEffect(() => {
    let active = true;
    invoke<ModelChecks>("diagnostics", { cloud: false }).then(
      (value) => {
        if (active) setChecks(value);
      },
      (error) => {
        if (active) setFailure(String(error));
      },
    );
    return () => {
      active = false;
    };
  }, []);

  if (failure) {
    return (
      <section className="first-run" role="status">
        <div>
          <strong>没有检测到可用的 AI 运行环境</strong>
          <p>诊断没有返回结果：{failure}</p>
          <p>
            先确认内置 Python 运行时（安装目录 runtime\python.exe）还在，再重新检查；
            缺少运行时与模型（{RUNTIME_SIZE} / {MODEL_SIZE}）不影响记录课堂。
          </p>
        </div>
        <button onClick={onOpenSettings}>前往设置</button>
      </section>
    );
  }
  if (!checks) return null;

  const gaps = missing(checks);
  if (!gaps.length) return null;

  return (
    <section className="first-run" role="status">
      <div>
        <strong>AI 运行环境还没装完</strong>
        {collapsed ? null : (
          <>
            <ul>
              {gaps.map((gap) => (
                <li key={gap}>{gap}</li>
              ))}
            </ul>
            <p>
              需要额外空间：运行时 {RUNTIME_SIZE}、模型 {MODEL_SIZE}，下载由应用内完成。
              课堂录音、导入与查看已有课堂不受影响。
            </p>
          </>
        )}
      </div>
      <div className="first-run-actions">
        <button onClick={onOpenSettings}>前往设置</button>
        <button className="ghost" onClick={() => setCollapsed((value) => !value)}>
          {collapsed ? "展开" : "收起"}
        </button>
      </div>
    </section>
  );
}
