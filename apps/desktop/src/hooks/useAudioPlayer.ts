import { useRef, useState } from "react";
import type { Asset } from "../types";

/** 播放器状态：当前录音、播放位置与待执行跳转。 */
export function useAudioPlayer(
  audios: Asset[],
  setError: (value: string) => void,
) {
  const [audioId, setAudioId] = useState("");
  const [playhead, setPlayhead] = useState(0);
  const player = useRef<HTMLAudioElement>(null);
  const pendingSeek = useRef<{
    asset: string;
    time: number;
    play: boolean;
  } | null>(null);
  const audio = audios.find((a) => a.id === audioId) ?? audios[0];

  function seekReady(asset: string) {
    const next = pendingSeek.current;
    const element = player.current;
    if (!next || next.asset !== asset || !element || !element.readyState)
      return;
    element.currentTime = next.time;
    pendingSeek.current = null;
    if (next.play) element.play().catch((e) => setError(String(e)));
  }

  function jump(asset: Asset, time: number, play = true) {
    pendingSeek.current = { asset: asset.id, time, play };
    setAudioId(asset.id);
    if (audio?.id === asset.id) seekReady(asset.id);
  }

  return {
    audio,
    audioId,
    setAudioId,
    playhead,
    setPlayhead,
    player,
    seekReady,
    jump,
  };
}
