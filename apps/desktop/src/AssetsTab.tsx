import React from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import type { Asset, Lesson } from "./types";
import { reading, rows } from "./lib/lesson";
import { Evidence } from "./Evidence";

/** 「资料」tab：课件图片预览、页面证据与录音关联。 */
export function AssetsTab({
  lesson,
  audios,
  sourceIssue,
  showSource,
  jump,
  setTab,
  run,
  edit,
}: {
  lesson: Lesson;
  audios: Asset[];
  sourceIssue: (asset: Asset) => string | null;
  showSource: (l: Lesson, a: Asset, index: number) => void;
  jump: (asset: Asset, time: number, play?: boolean) => void;
  setTab: (value: "笔记" | "转录" | "资料") => void;
  run: (fn: () => Promise<unknown>) => void;
  edit: (l: Lesson, key: string, value: string) => Promise<unknown>;
}) {
  return (
    <div className="reading-column">
      <h3>导入资料</h3>
      {lesson.assets.map((a) => (
        <article key={a.id}>
          <h4>{a.name}</h4>
          <small>{(a.size / 1048576).toFixed(2)} MiB</small>
          {a.kind === "audio" ? (
            <button
              onClick={() => {
                jump(a, 0, false);
                setTab("转录");
              }}
            >
              查看转录
            </button>
          ) : (
            <>
              {sourceIssue(a) && <p>{sourceIssue(a)}</p>}
              {a.kind === "images" && !sourceIssue(a) && (
                <img
                  className="asset-preview"
                  alt={a.name}
                  src={convertFileSrc(a.path)}
                />
              )}
              {rows(lesson, a).map((row, index) => (
                <div key={index} className="segment-controls">
                  <button
                    onClick={() => showSource(lesson, a, index)}
                  >
                    {row.page
                      ? "查看第 " + row.page + " 页"
                      : "查看材料证据"}
                  </button>
                  <p>{reading(lesson, a, index)}</p>
                  <Evidence
                    page={row.text}
                    confirmed={
                      lesson.edits[
                        a.id + "/row/" + index + "/link"
                      ]
                    }
                    save={(value) =>
                      run(() =>
                        edit(
                          lesson,
                          a.id + "/row/" + index + "/link",
                          value,
                        ),
                      )
                    }
                    clips={audios.flatMap((clip) =>
                      rows(lesson, clip).map((cue, i) => ({
                        id: clip.id + "-" + i,
                        name: clip.name,
                        start: cue.start ?? 0,
                        text: reading(lesson, clip, i),
                      })),
                    )}
                    onJump={(id) => {
                      const clip = audios.find((item) =>
                        id.startsWith(item.id + "-"),
                      );
                      if (clip)
                        showSource(
                          lesson,
                          clip,
                          Number(id.slice(clip.id.length + 1)),
                        );
                    }}
                  />
                </div>
              ))}
              {!rows(lesson, a).length && (
                <p>页面分析尚未保存。</p>
              )}
            </>
          )}
        </article>
      ))}
    </div>
  );
}
