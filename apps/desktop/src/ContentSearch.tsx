import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

type Hit = {
  lesson_id: string;
  kind: "note" | "transcript" | string;
  reference: number;
  asset_id: string | null;
  start_ms: number | null;
  snippet: string;
};

type Results = {
  query: string;
  /** `index` 表示 FTS 索引回答；`substring` 表示短查询走了扫描。 */
  strategy: "index" | "substring";
  hits: Hit[];
  truncated: boolean;
};

const kindLabel: Record<string, string> = {
  note: "笔记",
  transcript: "转录",
};

function clock(ms: number) {
  const total = Math.floor(ms / 1000);
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

/** 课堂内容的全文搜索：笔记与转录一起查，点结果直接跳到那节课。 */
export function ContentSearch({
  lessonTitle,
  onOpen,
}: {
  lessonTitle: (id: string) => string;
  onOpen: (id: string) => void;
}) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<Results | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  // 只让最后一次请求的结果落地：连续输入时先发的查询可能后回来。
  const latest = useRef(0);

  const run = useCallback(async (text: string) => {
    const ticket = ++latest.current;
    setBusy(true);
    setError("");
    try {
      const reply = await invoke<Results>("search_lessons", {
        query: text,
        limit: 40,
      });
      if (ticket === latest.current) setResults(reply);
    } catch (failure) {
      if (ticket === latest.current) {
        setResults(null);
        setError(String(failure));
      }
    } finally {
      if (ticket === latest.current) setBusy(false);
    }
  }, []);

  // 输入时防抖 200ms：每次按键都查库没有必要，而且会把结果刷得看不清。
  useEffect(() => {
    const text = query.trim();
    if (!text) {
      latest.current++;
      setResults(null);
      setError("");
      return;
    }
    const timer = setTimeout(() => void run(text), 200);
    return () => clearTimeout(timer);
  }, [query, run]);

  return (
    <section className="content-search">
      <h3>搜索课堂内容</h3>
      <label>
        笔记与转录
        <input
          type="search"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="输入关键词，中文与英文都可以"
        />
      </label>
      <div aria-live="polite">
        {busy && <p role="status">正在搜索…</p>}
        {error && <p role="alert">搜索失败：{error}</p>}
        {!busy && !error && results && results.hits.length === 0 && (
          <p>没有找到包含「{results.query}」的内容。</p>
        )}
        {results && results.hits.length > 0 && (
          <>
            <p className="content-search-meta">
              {results.hits.length} 条结果
              {results.truncated ? "（只显示前若干条）" : ""}
              {results.strategy === "substring"
                ? " · 少于三个字，按子串扫描"
                : " · 全文索引"}
            </p>
            <ul>
              {results.hits.map((hit) => (
                <li key={`${hit.kind}-${hit.reference}`}>
                  <button
                    type="button"
                    className="link-button"
                    onClick={() => onOpen(hit.lesson_id)}
                  >
                    {lessonTitle(hit.lesson_id)}
                  </button>
                  {" · "}
                  {kindLabel[hit.kind] ?? hit.kind}
                  {hit.start_ms != null && ` · ${clock(hit.start_ms)}`}
                  <div className="content-search-snippet">{hit.snippet}</div>
                </li>
              ))}
            </ul>
          </>
        )}
      </div>
    </section>
  );
}
