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
const inferenceFixture = http.createServer(async (req, res) => {
  let raw = "";
  for await (const chunk of req) raw += chunk;
  const prompt = JSON.parse(raw).messages[0].content;
  let content;
  if (prompt.includes("Restore punctuation"))
    content = { rows: ["Submit questions one to three."] };
  else if (prompt.includes("Course:"))
    content = { items: [{ kind: "task", text: "完成第 1–3 题", source: 0 }] };
  else
    content = {
      items: [{ text: "作业待确认", sources: [fixtureSource + "/0"] }],
    };
  res.writeHead(200, { "Content-Type": "application/json" });
  res.end(JSON.stringify({ message: { content: JSON.stringify(content) } }));
});
await new Promise((resolve) =>
  inferenceFixture.listen(0, "127.0.0.1", resolve),
);
const app = spawn(exe, [], {
  env: {
    ...process.env,
    CLASSROOM_DATA: dir,
    CLASSROOM_OLLAMA_PORT: String(inferenceFixture.address().port),
    WEBVIEW2_USER_DATA_FOLDER: path.join(dir, "webview"),
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=" + port,
  },
  windowsHide: true,
});
let socket;
try {
  let target;
  for (let i = 0; i < 100 && !target; i++) {
    await delay(200);
    try {
      target = (
        await (await fetch("http://127.0.0.1:" + port + "/json")).json()
      ).find((t) => t.type === "page" && t.url.includes("tauri.localhost"));
    } catch {}
  }
  assert.ok(target, "WebView2 page did not open");
  socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  let seq = 0;
  const pending = new Map();
  socket.onmessage = (e) => {
    const msg = JSON.parse(e.data);
    if (pending.has(msg.id)) {
      pending.get(msg.id)(msg);
      pending.delete(msg.id);
    }
  };
  async function evaluate(expression) {
    const id = ++seq;
    const response = new Promise((resolve) => pending.set(id, resolve));
    socket.send(
      JSON.stringify({
        id,
        method: "Runtime.evaluate",
        params: { expression, awaitPromise: true, returnByValue: true },
      }),
    );
    const msg = await response;
    if (msg.result?.exceptionDetails)
      throw Error(JSON.stringify(msg.result.exceptionDetails));
    return msg.result.result.value;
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
  const importing = invoke("import_lesson", {
    id: null,
    title: "Synthetic smoke test",
    date: "2026-11-23",
    course: "AP Calculus",
  });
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
 [NativePicker]::SendMessage([IntPtr]$edit.Current.NativeWindowHandle,12,[IntPtr]::Zero,$env:CLASSROOM_SMOKE_FILE) | Out-Null
 $open=$win.FindFirst([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::AutomationIdProperty,'1'))
 Start-Sleep -Milliseconds 300
 [NativePicker]::SendMessage([IntPtr]$win.Current.NativeWindowHandle,273,[IntPtr]1,$null) | Out-Null
 exit 0
 }
 Start-Sleep -Milliseconds 200
 };exit 1`;
  execFileSync("powershell.exe", ["-NoProfile", "-Command", ui], {
    env: { ...process.env, CLASSROOM_SMOKE_FILE: original },
    windowsHide: true,
    timeout: 25000,
  });
  const importedId = await Promise.race([
    importing,
    delay(12000, undefined, { ref: false }).then(() => {
      throw Error("File picker import timed out");
    }),
  ]);
  const [lesson] = (await invoke("catalog")).lessons;
  assert.equal(importedId, lesson.id);
  assert.equal(lesson.title, "Synthetic smoke test");
  assert.equal(lesson.assets[0].sha256.length, 64);
  assert.deepEqual(await fs.readFile(lesson.assets[0].path), wav);
  await evaluate(
    "[...document.querySelectorAll('nav button')].find(b=>b.textContent==='课堂').click()",
  );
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
  await invoke("revise", { id: lesson.id, key: "speaker-test", value: "老师" });
  assert.equal(
    (await invoke("catalog")).lessons[0].edits["speaker-test"],
    "老师",
  );
  await invoke("enqueue", { id: lesson.id });
  for (
    let i = 0;
    i < 80 &&
    !String((await invoke("catalog")).lessons[0].status).includes("处理暂停");
    i++
  )
    await delay(100);
  assert.match((await invoke("catalog")).lessons[0].status, /处理暂停/);
  // Resume from synthetic acoustic checkpoints; the actual Python worker calls the loopback fixture.
  fixtureSource = lesson.assets[0].id;
  execFileSync("python", [
    "-c",
    `import json,sqlite3,sys
db=sqlite3.connect(sys.argv[1]); sid,aid=sys.argv[2:]
row=json.loads(db.execute("select data from lessons where id=?",(sid,)).fetchone()[0])
row["results"][aid+"/asr"]=[{"start":0,"end":1,"text":"submit questions one to three"}]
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
  const finished = await complete();
  assert.equal(finished.results[fixtureSource + "/notes"][0].source, 0);
  assert.deepEqual(finished.summary[0].sources, [fixtureSource + "/0"]);
  const task =
    fixtureSource + "/note/" + JSON.stringify(["task", 0, "完成第 1–3 题"]);
  await invoke("revise", {
    id: lesson.id,
    key: task + "/status",
    value: "已确认",
  });
  await invoke("revise", {
    id: lesson.id,
    key: fixtureSource + "/row/0",
    value: "Do only questions 1–3.",
  });
  const regenerated = await complete();
  assert.equal(regenerated.edits[task + "/status"], "已确认");
  assert.equal(
    regenerated.results[fixtureSource + "/asr"][0].text,
    "submit questions one to three",
  );
  assert.ok(regenerated.history.length >= 3);
  await invoke("delete_lesson", { id: lesson.id });
  assert.equal((await invoke("catalog")).lessons.length, 0);
  assert.deepEqual(await fs.readFile(original), wav);
  console.log(
    "PASS native window, picker, SQLite, playback, failed inference, checkpoint resume with synthetic model responses, evidence links, confirmed task retention, deletion and original preservation",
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
