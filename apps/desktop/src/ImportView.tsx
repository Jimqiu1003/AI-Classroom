import React from "react";
import type { Catalog } from "./types";

/** 导入页：外部原件开关、拖入文件提示与课程/标题/日期表单。 */
export function ImportView({
  course,
  setCourse,
  title,
  setTitle,
  date,
  setDate,
  referenceOriginals,
  setReferenceOriginals,
  pending,
  data,
  busy,
  submit,
}: {
  course: string;
  setCourse: (value: string) => void;
  title: string;
  setTitle: (value: string) => void;
  date: string;
  setDate: (value: string) => void;
  referenceOriginals: boolean;
  setReferenceOriginals: (value: boolean) => void;
  pending: string[];
  data: Catalog;
  busy: boolean;
  submit: (process: boolean) => void;
}) {
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        const process =
          (e.nativeEvent as SubmitEvent).submitter?.getAttribute(
            "value",
          ) === "process";
        submit(process);
      }}
    >
      <h2>导入一节课</h2>
      <p className="page-lede">导入录音和可选课件，处理全程在本机完成。</p>
      <label>
        <input
          type="checkbox"
          checked={referenceOriginals}
          onChange={(event) => setReferenceOriginals(event.target.checked)}
          aria-describedby="external-source-help"
        />
        引用外部原件
      </label>
      <p id="external-source-help">
        默认将资料复制到课堂库。引用的原件保留在原位置，移动或修改后需重新导入，也不会随课堂库一起备份。
      </p>
      <p>
        {pending.length
          ? "已拖入：" + pending.join("、")
          : "可将录音和课件拖入窗口，或使用文件选择器。"}
      </p>
      <label>
        课程
        <input
          list="courses"
          required
          value={course}
          onChange={(e) => setCourse(e.target.value)}
        />
      </label>
      <datalist id="courses">
        {[
          ...new Set([
            ...data.courses,
            "AP Calculus",
            "English 11",
            "AP Computer Science A",
          ]),
        ].map((s) => (
          <option key={s}>{s}</option>
        ))}
      </datalist>
      <label>
        课堂标题
        <input
          required
          value={title}
          onChange={(e) => setTitle(e.target.value)}
        />
      </label>
      <label>
        日期
        <input
          type="date"
          required
          value={date}
          onChange={(e) => setDate(e.target.value)}
        />
      </label>
      <div className="inline-actions">
        <button type="submit" value="save" disabled={busy}>
          保存课堂
        </button>
        <button
          type="submit"
          className="primary"
          value="process"
          disabled={busy}
        >
          保存并处理
        </button>
      </div>
    </form>
  );
}
