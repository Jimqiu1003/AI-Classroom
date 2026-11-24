import React from "react";
type Reference = { id: string; name: string; start: number; text: string };
export function Evidence({
  page,
  clips,
  confirmed,
  save,
  onJump,
}: {
  page: string;
  clips: Reference[];
  confirmed: string | undefined;
  save: (v: string) => void;
  onJump?: (id: string) => void;
}) {
  const words = (s: string) =>
    new Set(s.toLowerCase().match(/[a-z]{4,}/g) || []);
  const tokens = words(page);
  const ranked = clips
    .map((c) => ({
      clip: c,
      score: [...words(c.text)].filter((w) => tokens.has(w)).length,
    }))
    .sort((a, b) => b.score - a.score);
  const suggestion = ranked[0]?.score >= 2 ? ranked[0].clip : undefined;
  const chosen = clips.find((c) => c.id === confirmed);
  return (
    <details>
      <summary>
        {chosen
          ? "已确认对应录音"
          : suggestion
            ? "可能对应录音 · 待确认"
            : "关联课堂录音"}
      </summary>
      {suggestion && !chosen && (
        <p>
          {suggestion.text}{" "}
          <button onClick={() => save(suggestion.id)}>确认这段讲解</button>
        </p>
      )}
      <label>
        手动选择片段
        <select value={confirmed || ""} onChange={(e) => save(e.target.value)}>
          <option value="">未确认</option>
          {clips.map((c) => (
            <option key={c.id} value={c.id}>
              {c.name} · {Math.floor(c.start)}s · {c.text.slice(0, 50)}
            </option>
          ))}
        </select>
      </label>
      {chosen &&
        (onJump ? (
          <button onClick={() => onJump(chosen.id)}>查看已确认片段</button>
        ) : (
          <a href={"#" + chosen.id}>查看已确认片段</a>
        ))}
    </details>
  );
}
