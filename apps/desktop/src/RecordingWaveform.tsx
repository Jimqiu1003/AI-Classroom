import React from "react";
import { invoke } from "@tauri-apps/api/core";

/**
 * 实时录音波形。
 *
 * # 数据是真的
 *
 * 每一根竖线都来自 `recording_waveform` 返回的一个 30ms 窗口的真实峰值。没有随机
 * 数、没有 CSS 循环动画、没有"跟着计时器长高"的假动作。麦克风静下来它就真的塌回
 * 中心线——这是这个组件唯一值得存在的原因。
 *
 * # 为什么是拉不是推
 *
 * 波形要 30 帧/秒。如果后端按这个节奏 emit，前端一旦掉帧事件就积压，
 * 积压的事件按顺序播完会让波形越滚越快，和真实录音脱节。改成前端每帧拉一次最新
 * 窗口：掉帧就是丢帧，画面永远停在"现在"。
 *
 * # 为什么用 canvas
 *
 * 一屏 500 多根竖线，做成 DOM 节点等于每帧 500 次 React 协调。canvas 只有一个
 * 元素，每帧一次重绘，录音一小时和录音一秒的渲染成本一样。
 */

type Snapshot = { peaks: number[]; rms: number[]; window_ms: number };

/** 竖线宽 + 间隔。参考图上大概是 1px 线、2px 空。 */
const SLOT_PX = 3;
/** 一根竖线最矮也有这么高：静音时不该完全消失，否则看起来像坏了。 */
const MIN_BAR_PX = 2;

export function RecordingWaveform({
  active,
  height = 96,
}: {
  /** 只有录音中才拉数据。待录时没有采集，画任何东西都是假的。 */
  active: boolean;
  height?: number;
}) {
  const canvas = React.useRef<HTMLCanvasElement>(null);
  // 用 ref 存快照，避免每帧 setState 触发 React 重渲染——那正是要避免的抖动来源。
  const snapshot = React.useRef<Snapshot | null>(null);

  React.useEffect(() => {
    if (!active) {
      snapshot.current = null;
      draw(canvas.current, null);
      return;
    }

    let alive = true;
    let frame = 0;
    let last = 0;
    // 约 30fps。60fps 对一条滚动波形没有视觉收益，只是多一倍 IPC。
    const INTERVAL = 33;

    const loop = async (now: number) => {
      if (!alive) return;
      frame = requestAnimationFrame(loop);
      if (now - last < INTERVAL) return;
      last = now;
      try {
        snapshot.current = await invoke<Snapshot>("recording_waveform");
      } catch {
        // 拉失败就保持上一帧。波形停一帧比空一帧好，也不必打扰用户。
        return;
      }
      if (alive) draw(canvas.current, snapshot.current);
    };

    frame = requestAnimationFrame(loop);
    return () => {
      alive = false;
      cancelAnimationFrame(frame);
    };
  }, [active]);

  // 窗口尺寸变化时重画最后一帧，否则会拉伸或留白。
  React.useEffect(() => {
    const node = canvas.current;
    if (!node) return;
    const observer = new ResizeObserver(() => draw(node, snapshot.current));
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  return (
    <canvas
      ref={canvas}
      className="waveform-canvas"
      style={{ height }}
      aria-hidden="true"
    />
  );
}

function draw(node: HTMLCanvasElement | null, data: Snapshot | null) {
  if (!node) return;
  const ratio = window.devicePixelRatio || 1;
  const width = node.clientWidth;
  const height = node.clientHeight;
  if (width === 0 || height === 0) return;

  // 只在尺寸真的变了才改 backing store：每帧重设 width 会清空画布并触发重排。
  const pixelWidth = Math.round(width * ratio);
  const pixelHeight = Math.round(height * ratio);
  if (node.width !== pixelWidth || node.height !== pixelHeight) {
    node.width = pixelWidth;
    node.height = pixelHeight;
  }

  const ctx = node.getContext("2d");
  if (!ctx) return;
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);

  ctx.fillStyle = "#242424";
  ctx.fillRect(0, 0, width, height);

  const mid = height / 2;

  // 中心线：极淡，只是给眼睛一个基准。
  ctx.fillStyle = "rgba(255, 255, 255, 0.06)";
  ctx.fillRect(0, Math.round(mid) - 0.5, width, 1);

  const capacity = Math.floor(width / SLOT_PX);
  if (!data || data.peaks.length === 0) return;

  const peaks = data.peaks;
  // 只画最新的那批：缓冲里有 256 个窗口，屏幕可能只放得下 400 根，取尾部即可。
  const visible = Math.min(capacity, peaks.length);
  const start = peaks.length - visible;
  // 波形从右侧开始生长，左边留白——和录音的时间轴一致：刚开录时右边只有一小段。
  const offset = capacity - visible;

  const half = mid - 4;
  for (let i = 0; i < visible; i += 1) {
    const value = peaks[start + i] / 1000;
    // 0.35 次幂的压缩：正常说话落在 0.05–0.3 之间，线性映射会全都贴在中心线
    // 附近，看着像没在录；平方根也不够。这个指数让中低音量也能看出形状，
    // 同时 0 仍然是 0——静音不会被抬起来。
    const scaled = Math.pow(Math.max(0, Math.min(1, value)), 0.35);
    const barHeight = Math.max(MIN_BAR_PX, scaled * half);

    const x = (offset + i) * SLOT_PX;
    // 越靠右越新、越亮。参考图的重点就是这个方向感。
    const freshness = capacity > 1 ? i / (capacity - 1) : 1;
    const grey = 96 + Math.round(freshness * 88);
    ctx.fillStyle = `rgb(${grey}, ${grey}, ${grey})`;

    ctx.fillRect(x, mid - barHeight, 1, barHeight * 2);
  }
}
