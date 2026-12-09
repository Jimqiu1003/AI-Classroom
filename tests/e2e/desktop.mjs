// Run against a release build on Windows with WebView2. All classroom data is temporary.
import assert from "node:assert/strict";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import net from "node:net";
import { spawn, execFileSync } from "node:child_process";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const schema4Only = process.argv.includes("--schema4-only");
const exe =
  process.argv.slice(2).find((argument) => argument !== "--schema4-only") ??
  fileURLToPath(
    new URL(
      "../../apps/desktop/src-tauri/target/release/classroom-companion.exe",
      import.meta.url,
    ),
  );
const dir = await fs.mkdtemp(
  // CI points this at runner.temp so the upload step and the run agree on a path.
  path.join(process.env.CLASSROOM_E2E_DIR || os.tmpdir(), "classroom-smoke-"),
);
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
let ollamaDownloads = 0;
const inferenceFixture = http.createServer(async (req, res) => {
  if (req.url === "/api/show" || req.url === "/api/pull") {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    assert.equal(JSON.parse(raw).model, "qwen3.5:4b");
    if (req.url === "/api/show") {
      res.writeHead(ollamaDownloads ? 200 : 404);
      res.end();
    } else {
      ollamaDownloads++;
      res.writeHead(200, { "Content-Type": "application/x-ndjson" });
      res.end('{"status":"pulling weights","total":128,"completed":128}\n{"status":"success"}\n');
    }
    return;
  }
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
  else if (prompt.includes("Study notes extraction"))
    content = {
      items: [
        { kind: "task", text: "完成第 1–3 题", source: 0 },
        {
          kind: "knowledge",
          text: "导数描述瞬时变化率（instantaneous rate of change）。",
          source: 2,
        },
        { kind: "task", text: "完成第 1–3 题", source: 3 },
      ],
    };
  else if (prompt.includes("整课学习笔记"))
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
      ],
    };
  else {
    tutorCalls++;
    assert.match(prompt, /瞬时变化率/);
    assert.doesNotMatch(prompt, /Roll call|完成第 1/);
    content = "合成讲解：导数给出某一点的切线斜率。";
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
# Import the real worker lazily: the asr branch below never calls run(), and a
# module-level import makes every asr run depend on the worker's own imports
# succeeding first.
req = json.load(sys.stdin)
try:
    if req.get("stage") == "asr" and (req.get("route") or {}).get("provider") == "DashScope":
        assert req["route"]["model"] == "qwen-audio-3.1-asr-flash-filetrans"
        print(json.dumps({
            "rows": [{"start":0, "end":0.4, "text":"submit questions one to three"},
                     {"start":0.4, "end":0.6, "text":"roll call and weekend chatter"},
                     {"start":0.6, "end":0.8, "text":"a derivative is an instantaneous rate of change"},
                     {"start":0.8, "end":1, "text":"reminder submit questions one to three"}],
            "speakers": [{"start":0,"end":0.8,"speaker":"SPEAKER_00"}],
            "usage": {"total_tokens":17},
        }))
        sys.exit(0)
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
    if req.get("stage") == "speech_connection":
        from worker import cloud_api
        config = req["request"]
        root = Path(__file__).with_name("mock-speech-vault")
        if config["action"] == "sample":
            selected = next(c for c in cloud_api.speech_connection(root, {"action": "list"})
                            if c["id"] == config["id"])
            assert selected["label"] == "Fixture Second"
            assert config["model"] == "qwen-audio-3.1-asr-flash-filetrans"
            marker = Path(__file__).with_name("mock-dashscope-submitted")
            if not config.get("taskId"):
                assert not marker.exists(), "sample was unexpectedly submitted twice"
                marker.touch()
                print(json.dumps({"status": "PENDING", "taskId": "mock-task-1"}))
            else:
                assert marker.exists() and config["taskId"] == "mock-task-1"
                print(json.dumps({"status": "SUCCEEDED", "taskId": "mock-task-1",
                                  "text": "Synthetic English sample.", "usage": {"total_tokens": 59}}))
        else:
            print(json.dumps(cloud_api.speech_connection(root, config)))
        sys.exit(0)
    from worker import cloud_api, ollama, run
    if req.get("route"):
        # Exercise real prompt generation via the loopback fixture without a paid API.
        def complete(config, prompt, image=None, structured=False):
            if config["provider"] == "DashScope":
                assert config["model"] == "qwen3.6-plus"
            else:
                assert config["provider"] == "OpenCode Go"
                assert config["model"] == "synthetic-test-model"
                assert config["protocol"] == "responses"
            return {"answer": ollama(prompt, image, structured)}
        cloud_api.complete = complete
    print(json.dumps(run(req), ensure_ascii=True))
except Exception as error:
    sys.exit(str(error))
`,
);
// The developer machine may point CLASSROOM_PYTHON at a full virtualenv while a
// hosted runner has no such override and uses the bundled runtime. Inheriting it
// here means the suite exercises a different interpreter than CI, so drop it.
const hostEnv = { ...process.env };
delete hostEnv.CLASSROOM_PYTHON;
const launch = (root = dir) =>
  spawn(binary, [], {
    env: {
      ...hostEnv,
      CLASSROOM_DATA: root,
      CLASSROOM_LLM: "qwen3.5:4b",
      CLASSROOM_OLLAMA_PORT: String(inferenceFixture.address().port),
      WEBVIEW2_USER_DATA_FOLDER: path.join(root, "webview"),
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=" + port,
    },
    windowsHide: true,
    stdio: ["ignore", "ignore", "inherit"],
  });
let socket;
let app = launch();
let failed = false;
let modelRoot;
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
      '(() => {const target = [...document.querySelectorAll("button,summary")].find(b => b.textContent.trim() === ' +
        JSON.stringify(text) +
        " && b.getClientRects().length); if (target) { target.focus(); target.click(); } return Boolean(target)})()",
    );
  async function capture(name) {
    const output = process.env.CLASSROOM_UX_EVIDENCE;
    if (!output) return;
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
  async function runSchema4Migration() {
    // Keep the lesson's legacy JSON shape realistic while making the expected
    // relational row counts explicit and larger than one.
    const legacyRoot = path.join(dir, "legacy-library");
    const legacyDb = path.join(legacyRoot, ".classroom-data", "classroom.db");
    await fs.mkdir(path.dirname(legacyDb), { recursive: true });
    const legacy = JSON.parse(await fs.readFile(
      new URL("../../apps/desktop/src-tauri/tests/fixtures/rc2.json", import.meta.url), "utf8",
    ));
    const legacyAudio = path.join(legacyRoot, "legacy.wav");
    await fs.writeFile(legacyAudio, wav);
    const legacyAsset = legacy.assets[0];
    legacyAsset.path = legacyAudio;
    legacyAsset.size = wav.byteLength;
    legacyAsset.sha256 = (await import("node:crypto")).createHash("sha256").update(wav).digest("hex");
    legacy.archived_at = null;
    if (schema4Only) {
      legacy.results[legacyAsset.id + "/asr"] = [
        { start: 0, end: 0.3, text: "阅读第二章。 Read chapter two." },
        { start: 0.3, end: 0.68, text: "导数描述瞬时变化率。 A derivative measures instantaneous change." },
        { start: 0.68, end: 1, text: "周五前完成复习。 Finish the review by Friday." },
      ];
      legacy.results[legacyAsset.id + "/notes"] = [
        { kind: "knowledge", text: "导数描述瞬时变化率。", source: 1 },
        { kind: "knowledge", text: "导数也表示切线斜率。", source: 1 },
        { kind: "task", text: "周五前完成第二章复习。", source: 2 },
      ];
      legacy.results[legacyAsset.id + "/speakers"] = [
        { start: 0, end: 0.68, speaker: "SPEAKER_00" },
        { start: 0.68, end: 1, speaker: "SPEAKER_01" },
      ];
    } else {
      legacy.results[legacyAsset.id + "/asr"][0].text = "阅读第二章。 Read chapter two.";
      legacy.results[legacyAsset.id + "/speakers"] = [
        { start: 0, end: 1, speaker: "SPEAKER_00" },
      ];
    }
    const resultCount = (stage) => legacy.assets.reduce(
      (count, asset) => count + (legacy.results[asset.id + "/" + stage]?.length ?? 0),
      0,
    );
    const expectedCounts = {
      assets: legacy.assets.length,
      notes: resultCount("notes"),
      transcript_segments: resultCount("asr"),
      speaker_segments: resultCount("speakers"),
    };
    assert.ok(expectedCounts.assets >= 1, "Schema 4 fixture must contain an asset");
    if (schema4Only) {
      assert.ok(expectedCounts.notes >= 2, "Schema 4 fixture must contain several notes");
      assert.ok(expectedCounts.transcript_segments >= 2, "Schema 4 fixture must contain several transcript segments");
      assert.ok(expectedCounts.speaker_segments >= 2, "Schema 4 fixture must contain several speaker segments");
    }
    execFileSync("python", ["-c", `import json, sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.executescript("""
      PRAGMA user_version=4;
      CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);
      CREATE TABLE courses(name TEXT PRIMARY KEY);
      CREATE TABLE jobs(lesson TEXT PRIMARY KEY);
      CREATE TABLE source_imports(batch TEXT, lesson TEXT, asset TEXT PRIMARY KEY, extension TEXT);
      CREATE TABLE removed_lessons(id TEXT PRIMARY KEY, data TEXT, removed_at TEXT);
      CREATE TABLE job_queue_order(lesson TEXT PRIMARY KEY, priority INTEGER, queued_at INTEGER);
      CREATE TABLE cloud_requests(
        sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT, text_chars INTEGER, images INTEGER,
        attempt_id TEXT, retry_of TEXT, attempt_no INTEGER NOT NULL DEFAULT 1,
        state TEXT NOT NULL DEFAULT 'succeeded', stage TEXT NOT NULL DEFAULT 'tutor', provider TEXT,
        request_fingerprint TEXT, error_class TEXT, error_http INTEGER, finished_at TEXT);
      CREATE UNIQUE INDEX cloud_attempt_id ON cloud_requests(attempt_id) WHERE attempt_id IS NOT NULL;
      CREATE INDEX cloud_attempt_open ON cloud_requests(state, sent_at);
    """)
    item=json.loads(sys.argv[2])
    db.execute("INSERT INTO courses VALUES (?)",(item["course"],))
    db.execute("INSERT INTO lessons VALUES (?,?)",(item["id"],sys.argv[2]))
`, legacyDb, JSON.stringify(legacy)]);
    socket.close();
    await new Promise((resolve) => { app.once("exit", resolve); app.kill(); });
    app = launch(legacyRoot);
    await connect();
    socket.onmessage = receive;
    await until(() => evaluate("!!window.__TAURI_INTERNALS__?.invoke"), "Legacy library did not start");
    assert.equal((await invoke("catalog")).lessons.length, 1);
    execFileSync("python", ["-c", `import sqlite3, sys
expected = {"assets": int(sys.argv[2]), "notes": int(sys.argv[3]),
            "transcript_segments": int(sys.argv[4]), "speaker_segments": int(sys.argv[5])}
with sqlite3.connect(sys.argv[1]) as db:
    assert db.execute("PRAGMA user_version").fetchone()[0] == 10
    legacy_rows = db.execute("SELECT legacy_json IS NOT NULL FROM lessons").fetchall()
    assert legacy_rows == [(1,)], ("legacy_json must be retained for every lesson", legacy_rows)
    for table, expected_count in expected.items():
        count = db.execute("SELECT count(*) FROM " + table).fetchone()[0]
        assert count == expected_count, (table, "expected", expected_count, "got", count)
`, legacyDb, expectedCounts.assets, expectedCounts.notes,
    expectedCounts.transcript_segments, expectedCounts.speaker_segments]);
    for (const [query, strategy] of [["阅读", "substring"], ["阅读第二章", "index"], ["chapter", "index"]]) {
      const found = await invoke("search_lessons", { query });
      assert.equal(found.strategy, strategy);
      assert.ok(found.hits.length, `Migrated lesson not found for ${query}`);
    }
    fixtureSource = legacyAsset.id;
    console.log("PASS nonempty v4 startup migration, relational counts and Chinese/English search");
    return { legacyDb, legacy, legacyAsset };
  }
  if (schema4Only) {
    await runSchema4Migration();
  } else {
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
  await click("设置");
  await until(() => click("添加 API"), "Speech API settings missing");
  async function addSpeech(name, key) {
    await evaluate(`(() => {
      const fields = [
        ["连接名称", ${JSON.stringify(name)}],
        ["Workspace ID（业务空间 ID）", "llm-fixture"],
        ["API Key", ${JSON.stringify(key)}]
      ];
      for (const [label, value] of fields) {
        const input = [...document.querySelectorAll("label")]
          .find(element => element.textContent.trim() === label).querySelector("input");
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, value);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      }
    })()`);
    await until(() => evaluate(`(() => {
      const save = [...document.querySelectorAll("button")].find(b => b.textContent.trim() === "加密保存 API");
      if (!save || save.disabled) return false;
      save.click();
      return true;
    })()`), "Speech API form did not become ready");
    await until(
      () => evaluate(`[...document.querySelectorAll('option')].some(o => o.text.includes(${JSON.stringify(name)}))`),
      "Speech API did not save",
    );
  }
  await addSpeech("Fixture First", "sk-ws-ASDFGHJKLZXCVBNMWERTYU");
  assert.ok(await evaluate("document.body.innerText.includes('sk-ws-AS******************YU')"));
  await until(() => click("添加 API"), "Could not add a second API");
  await addSpeech("Fixture Second", "sk-ws-AS" + "X".repeat(400) + "22");
  assert.ok(await evaluate(`["Fixture First", "Fixture Second"].every(name =>
    [...document.querySelectorAll("option")].some(option => option.text.includes(name)))`));
  for (const width of [1120, 620]) {
    await cdp("Emulation.setDeviceMetricsOverride", {
      width, height: 900, deviceScaleFactor: 1, mobile: false,
    });
    await until(() => evaluate(`(() => {
      const card = document.querySelector(".speech-api-settings");
      const select = card.querySelector(".speech-api-connections");
      const mask = card.querySelector(".speech-api-key code");
      const page = card.closest(".app-main");
      return card.scrollWidth === card.clientWidth && page.scrollWidth <= page.clientWidth + 1 &&
        select.getBoundingClientRect().right <= card.getBoundingClientRect().right &&
        mask.textContent === "sk-ws-AS******************22" &&
        select.selectedOptions[0].textContent.includes("尾号 22") &&
        !select.selectedOptions[0].textContent.includes("*");
    })()`), `Speech API card overflowed at ${width}px`);
  }
  await cdp("Emulation.clearDeviceMetricsOverride");
  console.log("PASS speech API layout with a 410-character key at 1120px and 620px");
  await evaluate("window.sampleConfirm = window.confirm; window.confirm = () => true;");
  await click("测试语音识别");
  await evaluate("window.confirm = window.sampleConfirm;");
  try {
    await until(
      () => evaluate("document.body.innerText.includes('Synthetic English sample.') && document.body.innerText.includes('59 Token')"),
      "DashScope did not show the transcript and usage",
      15000,
    );
  } catch (error) {
    const statuses = await evaluate("[...document.querySelectorAll('[role=status],[role=alert]')].map(node => node.textContent)");
    throw Error(`${error.message}: ${JSON.stringify(statuses)}`);
  }
  await click("查询上次测试");
  await until(
    () => evaluate("document.body.innerText.includes('语音识别测试成功')"),
    "DashScope could not recover the sample result",
  );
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
  function driveModelFolder() {
    const folderUi = `Add-Type -AssemblyName UIAutomationClient
Add-Type 'using System;using System.Runtime.InteropServices;public static class FolderPicker {
 [DllImport("user32.dll")]public static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")]public static extern bool SetForegroundWindow(IntPtr hwnd);
 [DllImport("user32.dll",CharSet=CharSet.Unicode)]public static extern IntPtr SendMessage(IntPtr hwnd,uint msg,IntPtr wp,string value);
}'
$root=[Windows.Automation.AutomationElement]::RootElement
$process=[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ProcessIdProperty,[int]${app.pid})
for($i=0;$i -lt 60;$i++){
  $win=$root.FindAll([Windows.Automation.TreeScope]::Children,$process) | Where-Object {$_.Current.ClassName -eq '#32770'} | Select-Object -First 1
  if(!$win){Start-Sleep -Milliseconds 150;continue}
  $hwnd=[IntPtr]$win.Current.NativeWindowHandle
  [FolderPicker]::SetForegroundWindow($hwnd) | Out-Null
  if([FolderPicker]::GetForegroundWindow() -ne $hwnd){throw 'Folder picker is not foreground'}
  $keys=New-Object -ComObject WScript.Shell
  $keys.SendKeys('%d')
  Start-Sleep -Milliseconds 250
  $edit=$win.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ClassNameProperty,'Edit')) | Where-Object {$_.Current.HasKeyboardFocus} | Select-Object -First 1
  if(!$edit){throw 'Folder address field is not active'}
  [FolderPicker]::SendMessage([IntPtr]$edit.Current.NativeWindowHandle,12,[IntPtr]::Zero,$env:CLASSROOM_SMOKE_MODEL_ROOT) | Out-Null
  if([FolderPicker]::GetForegroundWindow() -ne $hwnd){throw 'Folder picker lost focus'}
  $keys.SendKeys('{ENTER}')
  Start-Sleep -Milliseconds 500
  [FolderPicker]::SendMessage($hwnd,273,[IntPtr]1,$null) | Out-Null
  exit 0
}
throw 'Folder picker did not open'`;
    execFileSync("powershell.exe", ["-NoProfile", "-Command", folderUi], {
      env: { ...process.env, CLASSROOM_SMOKE_MODEL_ROOT: modelRoot },
      windowsHide: true,
      timeout: 20000,
    });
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
  modelRoot = path.join(path.dirname(dir), path.basename(dir) + "-共享 模型");
  await fs.mkdir(modelRoot);
  const pickingModelRoot = invoke("choose_model_store");
  driveModelFolder();
  assert.equal(
    await pickerResult(pickingModelRoot, "Model folder picker timed out"),
    modelRoot,
  );
  assert.equal((await invoke("model_setup", { mode: "hybrid", profile: "starter" })).pending_folder, true);
  await assert.rejects(invoke("install_model_setup", { mode: "hybrid", profile: "starter" }), /重启/);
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
  const cloudJob = {
    id: lesson.id,
    profile: "qwen",
    route: {
      provider: "OpenCode Go",
      model: "synthetic-test-model",
      protocol: "responses",
    },
  };
  const preview = await invoke("preview_cloud_lesson", cloudJob);
  assert.deepEqual(preview.assets, [lesson.assets[0].name]);
  await assert.rejects(invoke("enqueue", cloudJob), /重新授权/);
  await invoke("revise", {
    id: lesson.id,
    key: "speaker-test",
    value: "老师（核对后修改）",
  });
  await assert.rejects(
    invoke("enqueue", { ...cloudJob, approval: preview.approval }),
    /重新授权/,
  );
  assert.equal((await invoke("catalog")).lessons[0].queued, false);
  await invoke("revise", { id: lesson.id, key: "speaker-test", value: "老师" });
  const approved = await invoke("preview_cloud_lesson", cloudJob);
  await assert.rejects(
    invoke("enqueue", {
      ...cloudJob,
      route: { ...cloudJob.route, model: "another-test-model" },
      approval: approved.approval,
    }),
    /重新授权/,
  );
  await assert.rejects(
    invoke("enqueue", {
      ...cloudJob,
      route: { ...cloudJob.route, protocol: "chat-completions" },
      approval: approved.approval,
    }),
    /重新授权/,
  );
  // Open the meter before starting the run. The synthetic worker reports four
  // progress events in about four seconds and then fails; on a hosted runner the
  // UI work below takes longer than that, so a run started first can finish
  // before the first sample is read.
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
  await invoke("enqueue", { ...cloudJob, approval: approved.approval });
  await assert.rejects(
    invoke("archive_lesson", { id: lesson.id, archive: true }),
    /课堂正在/,
  );
  const seen = [];
  await until(async () => {
    const meter = await invoke("processing_audio");
    if (meter) seen.push(meter.covered);
    return meter?.covered === 50;
    // The synthetic worker needs 4.1s of progress events after a cold Python
    // start; eight seconds is not enough on a hosted runner.
  }, "ASR progress not observed", 30000);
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
  }, "Legacy worker did not enter ASR", 30000);
  assert.equal(await invoke("processing_audio"), null);
  await until(async () => {
    const current = (await invoke("catalog")).lessons[0];
    return !current.queued && current.status.includes("Legacy worker");
  }, "Legacy worker failure did not reach the persisted status");
  assert.equal(await invoke("processing_audio"), null);
  await invoke("enqueue", { id: lesson.id });
  await until(async () => {
    const current = (await invoke("catalog")).lessons[0];
    return current.queued && current.status.startsWith("处理中");
  }, "Worker did not start before termination");
  await invoke("stop_job", { id: lesson.id });
  await until(async () => {
    const current = (await invoke("catalog")).lessons[0];
    return !current.queued && current.status.includes("已终止") && !current.active_step;
  }, "Terminated job did not release its queue entry");
  assert.equal((await invoke("catalog")).lessons[0].edits["speaker-test"], "老师");
  assert.deepEqual(await fs.readFile(lesson.assets[0].path), wav);
  assert.equal(await invoke("processing_audio"), null);
  // Resume from synthetic acoustic checkpoints; the actual Python worker calls the loopback fixture.
  //
  // This step writes `lessons.data` directly and expects the app to read it back. That was
  // true when `data` was authoritative; now the relational tables are, and `legacy_json`
  // being non-null means `load` never looks at `data`. Rather than teach this fixture to
  // rebuild transcript_revisions/transcript_segments/stage_attempts by hand — which would
  // test the schema, not the resume — flip the documented read-path switch. It exists for
  // exactly this: "read the old source for a while". It is turned back off right after the
  // read, so the rest of the suite still exercises the relational path.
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
db.execute("update lessons set data=? where id=?",(json.dumps(row),sid))
db.execute("insert into app_settings(key,value) values('migration.read_from','json') "
           "on conflict(key) do update set value=excluded.value")
db.commit()`,
    path.join(dir, ".classroom-data", "classroom.db"),
    lesson.id,
    fixtureSource,
  ]);
  async function complete(options = {}) {
    await invoke("enqueue", { id: lesson.id, ...options });
    for (let i = 0; i < 120; i++) {
      await delay(100);
      const current = (await invoke("catalog")).lessons[0];
      if (current.status === "完成") return current;
      if (current.status.startsWith("处理暂停")) throw Error(current.status);
    }
    throw Error("Queue timeout");
  }
  const finalApproval = await invoke("preview_cloud_lesson", cloudJob);
  const finished = await complete({ ...cloudJob, approval: finalApproval.approval });
  // Hand the read path back to the tables for the remaining scenarios.
  execFileSync("python", [
    "-c",
    `import sqlite3,sys
db=sqlite3.connect(sys.argv[1])
recorded = db.execute("SELECT stage FROM cloud_requests WHERE model='synthetic-test-model' AND state='succeeded'").fetchall()
assert sorted(stage for stage, in recorded) == ["cleanup", "notes", "summary"], recorded
db.execute("delete from app_settings where key='migration.read_from'")
db.commit()`,
    path.join(dir, ".classroom-data", "classroom.db"),
  ]);
  assert.equal(finished.results[fixtureSource + "/notes"][0].source, 0);
  assert.deepEqual(finished.summary[0].sources, [fixtureSource + "/0"]);
  assert.equal(finished.summary_version, 2);
  assert.equal(finished.summary[1].kind, "knowledge");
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
  await click("课堂");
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
  await click("模型和资源中心");
  const cloudModels = await invoke("model_setup", { mode: "cloud", profile: "qwen" });
  assert.deepEqual(cloudModels.items, []);
  assert.equal(cloudModels.remaining, 0);
  const hybridModels = await invoke("model_setup", { mode: "hybrid", profile: "qwen" });
  assert.equal(hybridModels.items.length, 3);
  assert.equal(hybridModels.ollama_needed, false);
  await until(
    () => evaluate("document.body.innerText.includes('按处理方式安装模型')"),
    "Settings did not expose the built-in model catalog",
  );
  assert.equal((await invoke("local_ollama_status")).state, "missing");
  await invoke("pull_local_ollama_model");
  assert.equal((await invoke("local_ollama_status")).state, "available");
  assert.equal(ollamaDownloads, 1);
  await until(
    () => evaluate("document.body.innerText.includes('系统可用内存')"),
    "Windows resource data did not reach the Model Center",
  );
  await click("一键优化");
  await until(
    () => evaluate("[...document.querySelectorAll('[role=status]')].some(node => /可重建缓存|有任务等候/.test(node.textContent))"),
    "Resource optimization did not report its outcome",
  );
  assert.equal(await evaluate("document.activeElement.textContent.trim()"), "一键优化");
  await click("优化记录");
  await until(
    () => evaluate("document.body.innerText.includes('清理可重建缓存') || document.body.innerText.includes('等任务完成后再清理')"),
    "Resource history did not show the saved action",
  );
  await click("模型和资源中心");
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
  const afterRestart = await invoke("catalog");
  assert.equal(afterRestart.model_store.root, modelRoot);
  assert.equal((await invoke("model_setup", { mode: "hybrid", profile: "starter" })).pending_folder, false);
  console.log("PASS custom model store selected in the native picker and reused after restart");
  const archivedLesson = afterRestart.lessons[0];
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
  // Same reason as the resume step above: this hand-writes `lessons.data` and then expects
  // the app to read it. The read-path switch is turned on for the duration, because what is
  // under test is "a lesson from an older build still renders", not the relational schema.
  execFileSync("python", [
    "-c",
    `import json,sqlite3,sys
db=sqlite3.connect(sys.argv[1]); sid,aid=sys.argv[2:]
row=json.loads(db.execute("select data from lessons where id=?",(sid,)).fetchone()[0])
row.pop("summary_version",None)
row["summary"]=[{"text":"Legacy summary remains readable","sources":[aid+"/1"]}]
db.execute("update lessons set data=? where id=?",(json.dumps(row),sid))
db.execute("insert into app_settings(key,value) values('migration.read_from','json') "
           "on conflict(key) do update set value=excluded.value")
db.commit()`,
    path.join(dir, ".classroom-data", "classroom.db"),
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
  execFileSync("python", [
    "-c",
    `import sqlite3,sys
db=sqlite3.connect(sys.argv[1]);db.execute("delete from app_settings where key='migration.read_from'");db.commit()`,
    path.join(dir, ".classroom-data", "classroom.db"),
  ]);
  await invoke("delete_lesson", { id: lesson.id });
  assert.equal((await invoke("catalog")).lessons.length, 0);
  assert.deepEqual(await fs.readFile(original), wav);
  const { legacyDb, legacy, legacyAsset } = await runSchema4Migration();

  const cloudConfig = {
    id: legacy.id, profile: "cloud",
    route: { provider: "DashScope", model: "qwen3.6-plus", asr_model: "qwen-audio-3.1-asr-flash-filetrans",
             region: "cn-beijing", workspace: "llm-fixture", connection: "legacy-cn-beijing" },
  };
  fixtureSource = legacyAsset.id;
  const cloudPreview = await invoke("preview_cloud_lesson", cloudConfig);
  assert.equal(cloudPreview.uploadsAudio, true);
  await assert.rejects(invoke("enqueue", cloudConfig), /重新授权/);
  await invoke("enqueue", { ...cloudConfig, approval: cloudPreview.approval });
  await until(async () => {
    const current = (await invoke("catalog")).lessons[0];
    if (current.status.startsWith("处理暂停")) throw Error(current.status);
    return !current.queued && current.status === "完成";
  }, "Cloud-only lecture did not finish", 30000);
  const cloudLesson = (await invoke("catalog")).lessons[0];
  assert.equal(cloudLesson.results[fixtureSource + "/asr"][0].text, "submit questions one to three");
  assert.equal(cloudLesson.results[fixtureSource + "/speakers"][0].speaker, "SPEAKER_00");
  assert.equal(cloudLesson.artifacts[fixtureSource + "/asr"].length, 64);
  execFileSync("python", ["-c", `import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    assert db.execute("SELECT count(*) FROM cloud_requests WHERE stage='asr' AND state='succeeded'").fetchone() == (1,)
    assert db.execute("SELECT count(*) FROM artifact_refs WHERE artifact_id=?", (sys.argv[2],)).fetchone()[0] > 0
`, legacyDb, cloudLesson.artifacts[fixtureSource + "/asr"]]);
  console.log("PASS approved cloud audio through notes and artifact ledger without local model weights");
  console.log(
    "PASS native window, picker cancellation and import, SQLite, playback, failed inference, checkpoint resume with synthetic model responses, evidence links, confirmed task retention, measured progress validation and legacy worker fallback, transcript modes, compact drawer focus, theme, curated study notes and scoped tutor, rejecting stale cloud approval and accepting the approved mock workflow, cancelled cloud consent, legacy notes, archive / restart / restore, deletion and original preservation",
  );
  }
} catch (error) {
  failed = true;
  throw error;
} finally {
  inferenceFixture.close();
  socket?.close();
  app.kill();
  await delay(1000);
  // A failed run keeps its working directory so the uploaded artifacts actually
  // contain the database, logs and previews that explain the failure.
  if (failed || process.env.CLASSROOM_E2E_KEEP) {
    console.warn("E2E artifacts kept at", dir);
  } else {
    if (modelRoot) await fs.rmdir(modelRoot);
    await fs
      .rm(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 })
      .catch(() => console.warn("Temporary test directory:", dir));
  }
}
