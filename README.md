# AI Classroom Companion

把一节 60–90 分钟的英文课堂录音，变成**可回听、可核对、可修订**的双语学习笔记。

Windows 11 x64 · Tauri 2 + Rust + Python · 全本地、混合或全云端

[![Windows CI](https://github.com/Jimqiu1003/AI-Classroom/actions/workflows/windows.yml/badge.svg)](https://github.com/Jimqiu1003/AI-Classroom/actions/workflows/windows.yml)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)
[![Release](https://img.shields.io/badge/release-2.5.0-informational.svg)](https://github.com/Jimqiu1003/AI-Classroom/releases/tag/v2.5.0)

![学习首页](docs/images/home.png)

> English summary at the [bottom](#english).

## 它解决什么

课后回听一节课，多数人要花掉和上课差不多的时间，而且经常听了半天还是找不到"作业到底是什么"。

这个应用把这段过程变成可查的：

**听不全** → 在本机完成语音转录、说话人分离和时间对齐。支持阅读版、原始识别和逐句修订三种视图。

**抓不住重点** → 生成按主题组织的笔记，作业与课堂要求优先展示。知识点可以直接发起答疑。

**记了不敢信** → 每条结论都能回到证据：录音的秒数，或课件的页码。AI 说的和老师说的分得开。

**不想上传** → 录音默认不出本机。云端只在你看到发送范围并明确同意后使用。

## 快速开始

### 1. 安装应用

下载并运行 [2.5.0 安装包](https://github.com/Jimqiu1003/AI-Classroom/releases/tag/v2.5.0)（约 13 MB）。

同一个安装包可以首次安装，也可以原位更新已登记的应用。更新前请在处理中心等待任务完成或终止任务。

### 2. 选择处理方式

在首页首次选择，或打开 **设置 → 课堂处理方式**。

| 方式 | 处理流程 | 需要准备 |
|---|---|---|
| 全本地 | 语音处理和课堂整理均在本机完成 | 在模型和资源中心按需补齐语音模型、推理环境和 Ollama 模型 |
| 混合 | 本地处理语音，云端整理课堂 | 所需语音模型、推理环境和云端整理连接 |
| 全云端 | 百炼转录、分离说话人和整理 | 百炼连接。纯录音课堂无需下载本地 AI 权重 |

模型下载、许可与校验说明见 [验收与模型下载](docs/product/验收与模型下载.md)。**不要从不可信镜像获取可执行文件或模型权重。**

### 3. 导入课堂

打开应用 → 导入课堂 → 选择录音（MP3 / WAV / M4A），可选附上 PPT、PDF 或板书照片 → 等待处理 → 在课堂页阅读笔记、回听原音、修订转录。

## 系统要求

| | |
|---|---|
| 系统 | Windows 11 x64 |
| 显卡 | 完整本地推理配置使用 NVIDIA GPU。开发机为 RTX 5060 Laptop 8 GB 显存，更低显存配置尚未验证 |
| 内存 | 开发机 31.6 GB，最低需求尚未测量 |
| 磁盘 | 取决于模式。模型中心会在下载前显示所需空间 |
| 网络 | 云端处理与模型下载需要联网。组件齐备后，全本地处理可离线 |

上表里的"未验证"是事实，不是保守措辞：真实课堂的显存峰值和完整处理时间还没有实测数据，见[项目状态](#项目状态)。

## 隐私模型

- **录音保存在本机。** 全本地方式在本机完成转录、说话人分离和笔记生成。
- **云端需要显式授权。** 发送前展示资料范围。混合模式的课堂整理可发送转录和所需课件页面，全云端转录需要将录音发给所选百炼连接。
- **API Key 存在 Windows 凭据管理器**，不落在应用配置文件里。
- **云端请求在发出前记账。** 请求超时也不会留下空白——数据库里先有记录，再发出去。结果无法证明时标记为"未决"，**永不自动重发**，因为重发就是为同一份工作付两次钱。

## 架构

```
┌─────────────────────────────────────────────────┐
│ Tauri 2 桌面（Rust + React 19 + TypeScript）      │
│  任务调度 · 存储 · 证据链 · GPU 通道               │
└───────────────┬─────────────────────────────────┘
                │ JSONL IPC（心跳 + 帧协议）
┌───────────────▼─────────────────────────────────┐
│ Python Worker（独立进程，可单独替换）              │
│  ASR · 对齐 · 说话人分离 · 视觉理解 · 云端适配      │
└─────────────────────────────────────────────────┘
```

**为什么分两段**：Rust 管业务、存储和进程生命周期，不碰模型；Python 管推理，可以独立升级而不动桌面。Worker 崩溃不会带倒应用，桌面重启也不重跑已完成的阶段。

**关键设计**：

- 每个阶段的产物记录**输入身份**（上游产物哈希、资料哈希、提示词摘要、模型、选项）。改动提示词只重算受影响的阶段。
- 内容寻址的产物存储：同一份内容不会存两次，也不会被静默覆盖。
- 处理流程是可恢复的 DAG：任意阶段崩溃，重启从该阶段继续。

细节见[架构总览](docs/architecture/overview.md)与[数据契约](docs/architecture/data-contracts.md)。

## 搜索

课程库页面提供课堂内容搜索：笔记与转录一起查，结果给出来源课堂、位置（转录带时间点）和原文片段。

中文分词不走词典：索引按三字符滑窗切分，所以**三字及以上**的查询走全文索引，一字和两字的查询自动改为子串扫描并在界面上标注。这个差异是分词器的测量事实，不是取舍——`trigram` 无法表达两字符查询。

## 从源码构建

需要 Windows x64 MSVC、Windows SDK、Rust stable、Node.js 和 WebView2：

```powershell
npm --prefix apps/desktop ci
./scripts/release/build-windows.ps1
```

安装包输出到 `apps/desktop/src-tauri/target/release/distribution/`，构建脚本同时打印 SHA-256。

若终端找不到链接器，请使用 x64 Native Tools Command Prompt。Worker Runtime 的准备方式见脚本与[开发工作流](docs/development/workflow.md)。

## 测试与验收

| 层级 | 内容 | 状态 |
|---|---|---|
| 单元与静态检查 | Rust 268 项（桌面 188 + 存储 80）、Python 32 项，编译零警告 | ✅ 进 CI |
| 一键发布验证 | `scripts/release/verify-release.ps1` 串起全部 15 项自动检查 | ✅ 15/15 通过 |
| 合成资料 E2E | 18 个场景，真实 WebView2 | ✅ 进 CI |
| 发布契约 | 程序槽位、升级验证、敏感信息扫描 | ✅ 进 CI |
| 真实课堂库升级 | 用真实库副本验证 Schema 8 → 10，行数与内容逐项比对 | ⚠️ 手动（不带 fixture 时跳过） |
| 真实模型推理 | 识别质量、延迟、显存峰值 | ⬜ 未测 |
| 真实课堂验收 | 人工校对的端到端效果 | ⬜ 未测 |

前三层每次提交都跑。**空白的两层需要真实课堂样本和人工校对**：合成数据通过不代表真实课堂可用，这两件事不能互相替代。

真实课堂库升级那条只能手动跑，因为它需要一个真实的旧版数据库作为输入，而仓库里不放用户数据：

```powershell
$env:CLASSROOM_V8_FIXTURE = "<用 SQLite backup API 生成的旧库副本>"
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test schema_migration -- --ignored v8
```

详细的评估方法见[模型基准测试计划](docs/testing/benchmark.md)。

## 项目状态

最新版本 `2.5.0`。自动化验收覆盖安装升级与合成课堂流程。真实长录音的识别质量、首字延迟和显存峰值仍待测量。
发布前的人工验证清单见 `docs/architecture/release-manual-tests.md`。

已完成并经过测试：

- 数据安全：导入失败不留残缺，备份先校验再登记。
- 结果可追溯：每个产物记录输入身份，改动提示词只重算受影响的阶段。
- 云端请求不重复计费：同一个逻辑请求在「进行中 / 结局未知 / 已计费但结果不可用」三种状态下都不会被自动重发。
- 任务不会无声卡死：状态保存与队列记录同事务，中断的课堂会被标记为可继续。
- 中文全文搜索：笔记与转录一起查，一字、两字、三字以上都可搜。
- 模型库与课堂库分离：权重放在独立的共享目录，本机 14.5 GB 零拷贝接入。

尚未完成（如实列出，不是保守措辞）：

- **真实课堂的识别质量、首字延迟、显存占用暂无完整基准数据**。
- 安装包未签名。
- 云端供应商的真实调用只在开发环境验证过，CI 里没有凭据。
- **模型身份需要手动测一次**才生效（「模型和资源中心」→ 测量身份）。不测就没有模型摘要，换权重不会被发现；界面会明确显示「身份未测量」，不会假装在追踪。
- **模型迁移入口的界面没有目视验证**：命令、预览、逐文件校验、界面都做了（4 条测试通过），但这个按钮还没有人在真实窗口里点过。
- **`derived/` 下的文件从不被回收**。产物删除还没有按引用计数的设计，所以现在是一个文件都不碰（这是有意的，不是遗漏）。
- **录音设备异常（拔 USB 麦克风、蓝牙断开）没有真实硬件测试**，只有单元与恢复逻辑测试。
- **发布前的人工验证清单尚未执行**：`docs/architecture/release-manual-tests.md` 里的「阻塞」项全部还是「未测」。

## 文档

- [变更记录](CHANGELOG.md)：每个版本的用户可感知变更
- [架构总览](docs/architecture/overview.md)：组件职责、数据流、任务执行
- [数据契约](docs/architecture/data-contracts.md)：数据对象、证据关系、版本兼容
- [云端 Provider 与隐私](docs/product/cloud-providers.md)：授权、最小发送、密钥管理
- [模型基准测试计划](docs/testing/benchmark.md)：WER、DER、RTF、显存
- [验收标准](docs/product/acceptance.md)：功能范围与发布门槛
- [开发工作流](docs/development/workflow.md)：分支、PR、测试
- [架构决策记录](docs/decisions/README.md)：关键选择及原因
- [Agent 开发约定](AGENTS.md)：安全边界与协作规则

## 许可证

[Apache License 2.0](LICENSE)。

---

## English

**AI Classroom Companion** turns a 60–90 minute English class recording into bilingual study notes you can verify.

Import audio and optional slides, PDFs or whiteboard photos. Choose fully local processing, local speech with cloud notes, or cloud processing through an Alibaba Cloud Model Studio connection. Notes link back to the relevant audio timestamp or slide.

**Latest: `2.5.0`.** The model downloader shows pending files and disk usage, resumes interrupted downloads, and installs to a per-user or selected path. Real classroom benchmarks for speech recognition quality, latency and peak VRAM are pending.

**Requirements**: Windows 11 x64. Local inference can require an NVIDIA GPU and additional storage. Cloud-only audio processing needs no local model downloads.

Build from source with `npm --prefix apps/desktop ci` followed by `./scripts/release/build-windows.ps1`. Run release verification with `pwsh -NoProfile -File scripts/release/verify-release.ps1`.

Licensed under Apache 2.0.
