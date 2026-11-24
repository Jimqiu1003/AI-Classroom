// Run against a release build on Windows with WebView2. All classroom data is temporary.
import assert from "node:assert/strict";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import net from "node:net";
import { spawn, execFileSync } from "node:child_process";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const exe =
  process.argv[2] ??
  fileURLToPath(
    new URL(
      "../../apps/desktop/src-tauri/target/release/classroom-companion.exe",
      import.meta.url,
    ),
  );
const dir = await fs.mkdtemp(path.join(os.tmpdir(), "classroom-smoke-"));
const wav = Buffer.alloc(44 + 32000);
wav.write("RIFF");
wav.writeUInt32LE(wav.length - 8, 4);
wav.write("WAVEfmt ", 8);
wav.writeUInt32LE(16, 16);
wav.writeUInt16LE(1, 20);
wav.writeUInt16LE(1, 22);
wav.writeUInt32LE(16000, 24);
wav.writeUInt32LE(32000, 28);
wav.writeUInt16LE(2, 32);
wav.writeUInt16LE(16, 34);
wav.write("data", 36);
wav.writeUInt32LE(32000, 40);
const original = path.join(dir, "synthetic.wav");
await fs.writeFile(original, wav);
const server = net.createServer();
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const port = server.address().port;
await new Promise((resolve) => server.close(resolve));
const http = await import("node:http");
let fixtureSource = "";
let tutorCalls = 0;
let rejectSummary = false;
let delayFirstNotes = true;
const inferenceFixture = http.createServer(async (req, res) => {
  if (req.url === "/api/tags") {
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ models: [{ name: "qwen3.5:4b" }] }));
    return;
  }
  let raw = "";
  for await (const chunk of req) raw += chunk;
  const prompt = JSON.parse(raw).messages[0].content;
  let content;
  if (prompt.includes("Restore punctuation"))
    content = {
      rows: [
        "Submit questions one to three.",
        "Roll call and weekend chatter.",
        "A derivative is an instantaneous rate of change.",
        "Reminder: submit questions one to three.",
      ],
    };
  else if (prompt.includes("Study notes extraction")) {
    if (delayFirstNotes) {
      delayFirstNotes = false;
      await delay(6200);
    }
    content = {
      items: [
        { kind: "task", text: "完成第 1–3 题", source: 0 },
        {
          kind: "knowledge",
          text: "导数描述瞬时变化率（instantaneous rate of change）。",
          source: 2,
        },
        { kind: "task", text: "完成第 1–3 题", source: 3 },
        { kind: "instruction", text: "现在和同桌讨论", source: 1 },
      ],
    };
  } else if (prompt.includes("整课学习笔记"))
    content = {
      items: [
        {
          kind: "task",
          text: "完成第 1–3 题。未说明截止时间。",
          sources: [fixtureSource + "/0"],
        },
        {
          kind: "knowledge",
          topic: "导数",
          text: "导数描述瞬时变化率（instantaneous rate of change）。",
          sources: [fixtureSource + "/1"],
        },
        {
          kind: "instruction",
          text: "现在和同桌讨论",
          sources: [fixtureSource + "/3"],
        },
      ],
    };
  else {
    tutorCalls++;
    assert.match(prompt, /瞬时变化率/);
    assert.doesNotMatch(prompt, /Roll call|完成第 1/);
    content = "合成讲解：导数给出某一点的切线斜率。";
  }
  if (rejectSummary && prompt.includes("整课学习笔记")) {
    content = {
      items: [{ kind: "task", text: "无效引用", sources: ["missing/0"] }],
    };
  }
  res.writeHead(200, { "Content-Type": "application/json" });
  res.end(
    JSON.stringify({
      message: {
        content:
          typeof content === "string" ? content : JSON.stringify(content),
      },
    }),
  );
});
await new Promise((resolve) =>
  inferenceFixture.listen(0, "127.0.0.1", resolve),
);
const fixtureApp = path.join(dir, "app");
await fs.mkdir(fixtureApp);
const binary = path.join(fixtureApp, path.basename(exe));
await fs.copyFile(exe, binary);
await fs.cp(
  path.join(path.dirname(exe), "runtime"),
  path.join(fixtureApp, "runtime"),
  { recursive: true },
);
await fs.writeFile(
  path.join(fixtureApp, "worker.py"),
  `import json, sys, time
from pathlib import Path
sys.path.insert(0, ${JSON.stringify(path.dirname(exe).replaceAll("\\", "/"))})
from worker import run
req = json.load(sys.stdin)
try:
    if req.get("stage") == "asr":
        marker = Path(__file__).with_name("asr-attempted")
        if marker.exists():
            time.sleep(2)
            raise ValueError("Legacy worker with no progress messages")
        marker.touch()
        for covered in (20, 10, 150, 50):
            print("CLASSROOM_PROGRESS " + json.dumps({"covered":covered,"duration":100}), file=sys.stderr, flush=True)
            time.sleep(0.65)
        time.sleep(1.5)
        raise ValueError("Synthetic ASR failure")
    print(json.dumps(run(req), ensure_ascii=True))
except Exception as error:
    sys.exit(str(error))
`,
);
const launch = () =>
  spawn(binary, [], {
    env: {
      ...process.env,
      CLASSROOM_DATA: dir,
      CLASSROOM_OLLAMA_PORT: String(inferenceFixture.address().port),
      WEBVIEW2_USER_DATA_FOLDER: path.join(dir, "webview"),
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=" + port,
    },
    windowsHide: true,
    stdio: ["ignore", "ignore", "inherit"],
  });
let socket;
let app = launch();
try {
  async function connect() {
    let target,
      lastTargets = [],
      connectionError;
    for (let i = 0; i < 100 && !target && app.exitCode === null; i++) {
      await delay(200);
      try {
        lastTargets = await (
          await fetch("http://127.0.0.1:" + port + "/json/list")
        ).json();
        target = lastTargets.find(
          (t) => t.type === "page" && t.url.includes("tauri.localhost"),
        );
      } catch (error) {
        connectionError = error.cause?.code ?? error.message;
      }
    }
    assert.ok(
      target,
      `WebView2 page did not open (exit=${app.exitCode}, connection=${connectionError}, targets=${lastTargets.map((t) => t.url)})`,
    );
    socket = new WebSocket(target.webSocketDebuggerUrl);
    await new Promise((resolve, reject) => {
      socket.onopen = resolve;
      socket.onerror = reject;
    });
  }
  await connect();
  let seq = 0;
  const pending = new Map();
  function receive(e) {
    const msg = JSON.parse(e.data);
    if (pending.has(msg.id)) {
      pending.get(msg.id)(msg);
      pending.delete(msg.id);
    }
  }
  socket.onmessage = receive;
  async function cdp(method, params = {}) {
    const id = ++seq;
    const response = new Promise((resolve) => pending.set(id, resolve));
    socket.send(
      JSON.stringify({
        id,
        method,
        params,
      }),
    );
    const msg = await response;
    if (msg.error || msg.result?.exceptionDetails)
      throw Error(JSON.stringify(msg.error ?? msg.result.exceptionDetails));
    return msg.result;
  }
  async function evaluate(expression) {
    return (
      await cdp("Runtime.evaluate", {
        expression,
        awaitPromise: true,
        returnByValue: true,
        userGesture: true,
      })
    ).result.value;
  }
  async function until(predicate, message, timeout = 8000) {
    const start = Date.now();
    while (Date.now() - start < timeout) {
      if (await predicate()) return;
      await delay(120);
    }
    throw Error(message);
  }
  const click = (text) =>
    evaluate(
      '(() => {const target = [...document.querySelectorAll("button,summary")].find(b => (b.dataset.page ?? b.textContent.trim()) === ' +
        JSON.stringify(text) +
        " && b.getClientRects().length); if (target) { target.focus(); target.click(); } return Boolean(target)})()",
    );
  async function capture(name) {
    const output = process.env.CLASSROOM_UX_EVIDENCE;
    if (!output) return;
    await delay(180);
    assert.ok(
      await evaluate(`[document.documentElement, document.querySelector('#current-page')]
      .every(el => el && el.scrollWidth <= el.clientWidth + 1)`),
      `Unexpected horizontal overflow: ${name}`,
    );
    await fs.mkdir(output, { recursive: true });
    const result = await cdp("Page.captureScreenshot", { format: "png" });
    await fs.writeFile(
      path.join(output, name + ".png"),
      Buffer.from(result.data, "base64"),
    );
  }
  const invoke = (name, args = {}) =>
    evaluate(
      "window.__TAURI_INTERNALS__.invoke(" +
        JSON.stringify(name) +
        "," +
        JSON.stringify(args) +
        ")",
    );
  for (
    let i = 0;
    i < 40 && !(await evaluate("document.querySelector('h1')?.innerText"));
    i++
  )
    await delay(150);
  assert.equal(
    await evaluate("document.querySelector('h1').innerText"),
    "课堂学习伴侣",
  );
  assert.equal((await invoke("catalog")).lessons.length, 0);
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 1440,
    height: 900,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await until(
    () => evaluate("document.body.innerText.includes('开始第一节课堂')"),
    "Empty home missing",
  );
  await click("导入课堂");
  await until(
    () => evaluate("document.body.innerText.includes('导入一节课')"),
    "Import page missing",
  );
  await capture("import-1440");
  await click("首页");
  const lessonInput = {
    id: null,
    title: "Synthetic smoke test",
    date: "2026-11-23",
    course: "AP Calculus",
  };
  // Fill only the file picker that belongs to this isolated process.
  const ui = `Add-Type -AssemblyName UIAutomationClient
 $root=[Windows.Automation.AutomationElement]::RootElement
 $condition=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ProcessIdProperty,[int]${app.pid})
 Start-Sleep -Milliseconds 1800
 for($i=0;$i -lt 60;$i++){
 $windows=$root.FindAll([Windows.Automation.TreeScope]::Children,$condition)
 foreach($win in $windows){
 $file=$win.FindFirst([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::AutomationIdProperty,'1148'))
 if(!$file){continue}
 $edit=$file.FindFirst([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty,[Windows.Automation.ControlType]::Edit))
 $edit=$win.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ClassNameProperty,'Edit')) | Where-Object { $_.Current.AutomationId -eq '1148' } | Select-Object -First 1
 if(!$edit){continue}
 Add-Type 'using System;using System.Runtime.InteropServices;public static class NativePicker{[DllImport("user32.dll",CharSet=CharSet.Unicode)]public static extern IntPtr SendMessage(IntPtr handle,uint msg,IntPtr wp,string value);}'
 if($env:CLASSROOM_SMOKE_CANCEL -eq '1') {
   [NativePicker]::SendMessage([IntPtr]$win.Current.NativeWindowHandle,273,[IntPtr]2,$null) | Out-Null
   exit 0
 }
 [NativePicker]::SendMessage([IntPtr]$edit.Current.NativeWindowHandle,12,[IntPtr]::Zero,$env:CLASSROOM_SMOKE_FILE) | Out-Null
 $open=$win.FindFirst([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::AutomationIdProperty,'1'))
 Start-Sleep -Milliseconds 300
 [NativePicker]::SendMessage([IntPtr]$win.Current.NativeWindowHandle,273,[IntPtr]1,$null) | Out-Null
 exit 0
 }
 Start-Sleep -Milliseconds 200
 };exit 1`;
  function drivePicker(cancel = false) {
    execFileSync("powershell.exe", ["-NoProfile", "-Command", ui], {
      env: {
        ...process.env,
        CLASSROOM_SMOKE_FILE: original,
        CLASSROOM_SMOKE_CANCEL: cancel ? "1" : "0",
      },
      windowsHide: true,
      timeout: 25000,
    });
  }
  function pickerResult(pending, error) {
    return Promise.race([
      pending,
      delay(12000, undefined, { ref: false }).then(() => {
        throw Error(error);
      }),
    ]);
  }
  const cancelling = invoke("import_lesson", lessonInput);
  drivePicker(true);
  assert.equal(
    await pickerResult(cancelling, "File picker cancellation timed out"),
    null,
  );
  assert.equal((await invoke("catalog")).lessons.length, 0);
  const importing = invoke("import_lesson", lessonInput);
  drivePicker();
  const importedId = await pickerResult(
    importing,
    "File picker import timed out",
  );
  const [lesson] = (await invoke("catalog")).lessons;
  assert.equal(importedId, lesson.id);
  assert.equal(lesson.title, "Synthetic smoke test");
  assert.equal(lesson.assets[0].sha256.length, 64);
  assert.deepEqual(await fs.readFile(lesson.assets[0].path), wav);
  await until(() => click("课堂"), "Classroom navigation missing");
  for (
    let i = 0;
    i < 40 && !(await evaluate("!!document.querySelector('audio')"));
    i++
  )
    await delay(200);
  assert.equal(
    await evaluate(
      "new Promise(r=>{let a=document.querySelector('audio');a.onloadedmetadata=()=>r(a.duration);a.onerror=()=>r(-1);a.load();setTimeout(()=>r(-2),5000)})",
    ),
    1,
  );
  assert.ok(
    await evaluate("document.body.innerText.includes('Synthetic smoke test')"),
  );
  await evaluate(
    "(() => {const audio = document.querySelector('audio'); audio.currentTime = 0.5; window.smokeAudio = audio;})()",
  );
  await click("转录");
  assert.ok(
    await evaluate(
      "document.querySelector('audio') === window.smokeAudio && Math.abs(window.smokeAudio.currentTime - 0.5) < 0.05",
    ),
  );
  await click("笔记");
  await invoke("revise", { id: lesson.id, key: "speaker-test", value: "老师" });
  assert.equal(
    (await invoke("catalog")).lessons[0].edits["speaker-test"],
    "老师",
  );
  await invoke("enqueue", { id: lesson.id });
  await assert.rejects(
    invoke("archive_lesson", { id: lesson.id, archive: true }),
    /课堂正在/,
  );
  await until(
    () =>
      evaluate(
        "[...document.querySelectorAll('summary')].some(e => e.textContent.includes('处理详情'))",
      ),
    "Processing detail missing",
  );
  await evaluate(
    "[...document.querySelectorAll('summary')].find(e => e.textContent.includes('处理详情')).click()",
  );
  const seen = [];
  await until(async () => {
    const meter = await invoke("processing_audio");
    if (meter) seen.push(meter.covered);
    return meter?.covered === 50;
  }, "ASR progress not observed");
  assert.ok(
    seen.includes(20) &&
      seen.every((v, i) => [20, 50].includes(v) && (!i || v >= seen[i - 1])),
  );
  for (
    let i = 0;
    i < 80 &&
    !String((await invoke("catalog")).lessons[0].status).includes("处理暂停");
    i++
  )
    await delay(100);
  assert.match((await invoke("catalog")).lessons[0].status, /处理暂停/);
  assert.equal(await invoke("processing_audio"), null);
  await until(
    async () => !(await invoke("catalog")).lessons[0].queued,
    "The failed queue entry was not cleared",
  );
  await invoke("enqueue", { id: lesson.id });
  await until(async () => {
    const current = (await invoke("catalog")).lessons[0];
    return (
      current.active_step?.endsWith("/asr") &&
      current.status.startsWith("处理中")
    );
  }, "Legacy worker did not enter ASR");
  assert.equal(await invoke("processing_audio"), null);
  await until(async () => {
    const current = (await invoke("catalog")).lessons[0];
    return !current.queued && current.status.includes("Legacy worker");
  }, "Legacy worker failure did not reach the persisted status");
  assert.equal(await invoke("processing_audio"), null);
  // Resume from synthetic acoustic checkpoints; the actual Python worker calls the loopback fixture.
  fixtureSource = lesson.assets[0].id;
  execFileSync("python", [
    "-c",
    `import json,sqlite3,sys
db=sqlite3.connect(sys.argv[1]); sid,aid=sys.argv[2:]
row=json.loads(db.execute("select data from lessons where id=?",(sid,)).fetchone()[0])
row["results"][aid+"/asr"]=[{"start":0,"end":0.4,"text":"submit questions one to three"},
    {"start":0.4,"end":0.6,"text":"roll call and weekend chatter"},
    {"start":0.6,"end":0.8,"text":"a derivative is an instantaneous rate of change"},
    {"start":0.8,"end":1,"text":"reminder submit questions one to three"}]
row["results"][aid+"/speakers"]=[{"start":0,"end":1,"speaker":"SPEAKER_00"}]
db.execute("update lessons set data=? where id=?",(json.dumps(row),sid));db.commit()`,
    path.join(dir, "database", "classroom.db"),
    lesson.id,
    fixtureSource,
  ]);
  async function complete() {
    await invoke("enqueue", { id: lesson.id });
    for (let i = 0; i < 120; i++) {
      await delay(100);
      const current = (await invoke("catalog")).lessons[0];
      if (current.status === "完成") return current;
      if (current.status.startsWith("处理暂停")) throw Error(current.status);
    }
    throw Error("Queue timeout");
  }
  const finishing = complete();
  await until(
    () =>
      evaluate(
        "document.querySelector('progress[aria-label=笔记批次进度]')?.value === 0 && document.body.innerText.includes('等待模型回复')",
      ),
    "Live notes progress is missing",
    11000,
  );
  await capture("notes-batch-wait");
  const finished = await finishing;
  const noteEvents = await invoke("notes_progress", {
    id: lesson.id,
    asset: fixtureSource,
  });
  assert.deepEqual(
    noteEvents.map((e) => e.event),
    ["start", "request", "batch_done", "done"],
  );
  assert.ok(noteEvents.every((e) => e.total === 1));
  assert.equal(noteEvents.at(-1).completed, 1);
  assert.equal(finished.results[fixtureSource + "/notes"][0].source, 0);
  assert.deepEqual(finished.summary[0].sources, [fixtureSource + "/0"]);
  assert.equal(finished.summary_version, 2);
  assert.equal(finished.summary[1].kind, "knowledge");
  const emptyLibrary = path.join(dir, "empty-library");
  await fs.mkdir(emptyLibrary);
  assert.equal(
    (await invoke("inspect_data", { path: emptyLibrary })).kind,
    "empty",
  );
  await assert.rejects(fs.stat(path.join(emptyLibrary, "database")), {
    code: "ENOENT",
  });
  assert.equal((await invoke("inspect_data", { path: dir })).kind, "existing");
  const task =
    fixtureSource + "/note/" + JSON.stringify(["task", 0, "完成第 1–3 题"]);
  await invoke("revise", {
    id: lesson.id,
    key: task + "/status",
    value: "已确认",
  });
  assert.deepEqual(
    (await invoke("catalog")).lessons[0].summary,
    finished.summary,
  );
  await invoke("revise", {
    id: lesson.id,
    key: fixtureSource + "/row/0",
    value: "Do only questions 1–3.",
  });
  const pendingRevision = (await invoke("catalog")).lessons[0];
  assert.deepEqual(pendingRevision.summary, finished.summary);
  assert.equal(pendingRevision.summary_dirty, true);
  assert.equal(pendingRevision.summary_sources[fixtureSource][0].source, 0);
  rejectSummary = true;
  await assert.rejects(complete(), /处理暂停/);
  await until(
    async () => !(await invoke("catalog")).lessons[0].queued,
    "Failed note regeneration did not leave the queue",
  );
  assert.deepEqual(
    (await invoke("catalog")).lessons[0].summary,
    finished.summary,
  );
  rejectSummary = false;
  const regenerated = await complete();
  assert.deepEqual(regenerated.note_versions[0].summary, finished.summary);
  assert.equal(regenerated.summary_dirty, false);
  assert.equal(regenerated.edits[task + "/status"], "已确认");
  assert.equal(
    regenerated.results[fixtureSource + "/asr"][0].text,
    "submit questions one to three",
  );
  assert.ok(regenerated.history.length >= 3);
  await until(() => click("转录"), "Transcript tab not visible");
  await until(
    () =>
      evaluate("document.body.innerText.includes('Do only questions 1–3.')"),
    "Corrected transcript did not render",
  );
  await click("原始识别");
  await until(
    () =>
      evaluate(
        "document.body.innerText.includes('submit questions one to three')",
      ),
    "Raw transcript did not render",
  );
  await click("原始识别");
  await capture("transcript-wide");
  await click("笔记");
  await until(
    () => evaluate("document.body.innerText.includes('完成第 1–3 题')"),
    "Homework note not visible",
  );
  const selectVersion = (value) =>
    evaluate(`(() => {
    const select = document.querySelector('.note-version select');
    if (!select) return false;
    select.value = ${JSON.stringify(value)};
    select.dispatchEvent(new Event("change", {bubbles:true}));
    return true;
  })()`);
  await until(
    () => evaluate("!!document.querySelector('.note-version select')"),
    "Updated note versions did not reach the React catalog",
  );
  assert.ok(await selectVersion("0"));
  await until(
    () =>
      evaluate(
        "document.querySelector('.history-notes')?.innerText.includes('历史笔记')",
      ),
    "Historical notes not visible",
  );
  assert.ok(
    await evaluate(
      "document.querySelectorAll('.history-notes button').length > 0",
    ),
  );
  assert.ok(await selectVersion("-1"));
  await until(
    () => evaluate("!document.querySelector('.history-notes')"),
    "Could not return to the current note version",
  );
  assert.equal(
    await evaluate("document.body.innerText.includes('Roll call')"),
    false,
  );
  assert.equal(
    await evaluate(
      "(document.body.innerText.match(/完成第 1–3 题/g) || []).length",
    ),
    1,
  );
  assert.ok(
    await evaluate(
      "[...document.querySelectorAll('h3')].some(h => h.textContent === '导数')",
    ),
  );
  await evaluate("document.documentElement.dataset.theme = 'light'");
  await capture("study-notes-wide");
  await click("作业");
  await until(
    () =>
      evaluate(
        "document.querySelector('.assignment-row')?.innerText.includes('完成第 1–3 题')",
      ),
    "Global assignment missing",
  );
  assert.equal(
    await evaluate("document.querySelectorAll('.assignment-row').length"),
    1,
  );
  assert.equal(
    await evaluate(
      "document.querySelector('.assignment-section').innerText.includes('现在和同桌讨论')",
    ),
    false,
  );
  await evaluate(`(() => {
    const field = document.querySelector('.assignment-row select[aria-label^="任务状态"]');
    field.value = '已完成'; field.dispatchEvent(new Event('change', {bubbles:true}));
  })()`);
  await until(
    async () =>
      Object.values((await invoke("catalog")).lessons[0].edits).includes(
        "已完成",
      ),
    "Assignment update not saved",
  );
  await capture("assignments-1440");
  await click("课堂");
  await until(
    () =>
      evaluate(
        "document.querySelector('.assignment-row select[aria-label^=\"任务状态\"]')?.value === '已完成'",
      ),
    "Assignment status differs between views",
  );
  await click("资料");
  await capture("materials-1440");
  await click("首页");
  await capture("overview-1440");
  await click("课程库");
  await capture("classes-1440");
  await click("处理中心");
  await capture("processing-1440");
  await click("答疑");
  await capture("independent-tutor-1440");
  await click("课堂");
  await click("笔记");
  await evaluate("delete document.documentElement.dataset.theme");
  await evaluate(
    "Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async (text) => { window.smokeClipboard = text; } } })",
  );
  await click("复制精选上下文到 GPT");
  await until(
    () => evaluate("document.body.innerText.includes('已复制精选上下文')"),
    "Curated clipboard feedback missing",
  );
  const clipboard = await evaluate("window.smokeClipboard");
  assert.match(clipboard, /瞬时变化率/);
  assert.doesNotMatch(clipboard, /Roll call|完成第 1/);
  await evaluate("delete navigator.clipboard");
  await click("让 AI 再讲一遍");
  await until(
    () =>
      evaluate(
        "[...document.querySelectorAll('textarea')].some(t => t.value.includes('瞬时变化率'))",
      ),
    "Scoped tutor draft not populated",
  );
  assert.equal(
    await evaluate(
      "[...document.querySelectorAll('textarea')].some(t => t.value.includes('Roll call') || t.value.includes('完成第 1'))",
    ),
    false,
  );
  await evaluate(
    "window.smokeConfirm = window.confirm; window.confirm = (text) => { window.smokeConsent = text; return false; }",
  );
  const cloudToggle =
    "[...document.querySelectorAll('label')].find(l => l.textContent.includes('使用云端')).querySelector('input')";
  await evaluate(cloudToggle + ".click()");
  await click("提问");
  await until(
    () => evaluate("window.smokeConsent?.includes('授权向')"),
    "Cloud consent was not requested",
  );
  assert.equal(tutorCalls, 0);
  await evaluate(
    cloudToggle + ".click(); window.confirm = window.smokeConfirm",
  );
  await until(
    () =>
      evaluate(
        "!(" +
          cloudToggle +
          ").checked && [...document.querySelectorAll('button')].some(b => b.textContent.trim() === '提问' && !b.disabled)",
      ),
    "Tutor did not return to local mode",
  );
  await click("提问");
  await until(
    () => evaluate("document.body.innerText.includes('合成讲解')"),
    "Local tutor reply missing",
  );
  assert.equal(tutorCalls, 1);
  await capture("scoped-tutor-wide");
  await click("关闭");
  await click("查看来源");
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 1024,
    height: 720,
    deviceScaleFactor: 1.25,
    mobile: false,
  });
  await evaluate(
    `(() => { const source = [...document.querySelectorAll("button")].find(b=>b.getClientRects().length && b.textContent.trim().startsWith("来源 ·")); source.focus(); source.click(); })()`,
  );
  await until(
    () => evaluate("!!document.querySelector('dialog[open]')"),
    "Compact source drawer not open",
  );
  await capture("source-compact-125");
  await cdp("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
    windowsVirtualKeyCode: 27,
  });
  await until(
    () => evaluate("!document.querySelector('dialog[open]')"),
    "Escape did not close the drawer",
  );
  await until(
    () =>
      evaluate(
        "document.activeElement.textContent.trim().startsWith('来源 ·')",
      ),
    "Source button did not regain keyboard focus",
  );
  await click("设置");
  await until(
    () => evaluate("document.body.innerText.includes('外观与阅读')"),
    "Settings not visible",
  );
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 800,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await capture("settings-1280");
  await evaluate(
    `(() => { const select=[...document.querySelectorAll("label")].find(x=>x.textContent.startsWith("外观")).querySelector("select");select.value="dark";select.dispatchEvent(new Event("change",{bubbles:true})); })()`,
  );
  await cdp("Emulation.setDeviceMetricsOverride", {
    width: 683,
    height: 480,
    deviceScaleFactor: 1.5,
    mobile: false,
  });
  await until(
    () => evaluate("document.documentElement.dataset.theme==='dark'"),
    "Dark theme was not applied",
  );
  assert.ok(
    await evaluate(
      "document.documentElement.scrollWidth===document.documentElement.clientWidth && document.querySelector('.app-main').scrollWidth===document.querySelector('.app-main').clientWidth",
    ),
  );
  await capture("settings-compact-dark-150");
  await invoke("archive_lesson", { id: lesson.id, archive: true });
  await assert.rejects(invoke("enqueue", { id: lesson.id }), /请先恢复/);
  assert.deepEqual(await fs.readFile(lesson.assets[0].path), wav);
  socket.close();
  await new Promise((resolve) => {
    app.once("exit", resolve);
    app.kill();
  });
  app = launch();
  await connect();
  socket.onmessage = receive;
  await until(
    () =>
      evaluate(
        "typeof window.__TAURI_INTERNALS__?.invoke === 'function' && !!document.querySelector('h1')",
      ),
    "Desktop did not finish loading after restart",
  );
  const archivedLesson = (await invoke("catalog")).lessons[0];
  assert.ok(archivedLesson.archived_at);
  assert.equal(
    archivedLesson.edits[fixtureSource + "/row/0"],
    "Do only questions 1–3.",
  );
  await until(() => click("课程库"), "Library not visible after restart");
  await click("已归档");
  await until(
    () => evaluate("document.body.innerText.includes('Synthetic smoke test')"),
    "Archived lesson not in archive view",
  );
  await invoke("archive_lesson", { id: lesson.id, archive: false });
  assert.equal((await invoke("catalog")).lessons[0].archived_at, null);
  execFileSync("python", [
    "-c",
    `import json,sqlite3,sys
db=sqlite3.connect(sys.argv[1]); sid,aid=sys.argv[2:]
row=json.loads(db.execute("select data from lessons where id=?",(sid,)).fetchone()[0])
row.pop("summary_version",None)
row["summary"]=[{"text":"Legacy summary remains readable","sources":[aid+"/1"]}]
db.execute("update lessons set data=? where id=?",(json.dumps(row),sid));db.commit()`,
    path.join(dir, "database", "classroom.db"),
    lesson.id,
    fixtureSource,
  ]);
  await invoke("rename_lesson", { id: lesson.id, title: lesson.title });
  await click("课堂");
  await until(
    () =>
      evaluate(
        "document.body.innerText.includes('Legacy summary remains readable')",
      ),
    "Legacy summary not visible",
  );
  await invoke("delete_lesson", { id: lesson.id });
  assert.equal((await invoke("catalog")).lessons.length, 0);
  assert.deepEqual(await fs.readFile(original), wav);
  const closing = new Promise((resolve) =>
    app.once("exit", (code) => resolve(code)),
  );
  execFileSync(
    "powershell.exe",
    [
      "-NoProfile",
      "-Command",
      `if (!(Get-Process -Id ${app.pid}).CloseMainWindow()) { exit 1 }`,
    ],
    { windowsHide: true },
  );
  assert.equal(await Promise.race([closing, delay(8000, "timeout")]), 0);
  console.log(
    "PASS native window, picker cancellation and import, SQLite, playback, failed inference, checkpoint resume with synthetic model responses, evidence links, confirmed task retention, measured progress validation and legacy worker fallback, transcript modes, compact drawer focus, theme, curated study notes and scoped tutor and cancelled cloud consent, legacy notes, archive / restart / restore, deletion and original preservation",
  );
} finally {
  inferenceFixture.close();
  socket?.close();
  app.kill();
  await delay(1000);
  await fs
    .rm(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 })
    .catch(() => console.warn("Temporary test directory:", dir));
}
