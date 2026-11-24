# AI Classroom Companion

AI Classroom Companion（AI 课堂学习伴侣）是一款 Windows 学习应用。它将课后导入的英文课堂录音、PPT、PDF 和板书照片整理为可查证的双语 **AI笔记**，帮助学生理解老师的讲解、核对作业并复习专业英语。

## V1 目标

- 导入 60–90 分钟的课堂录音，在本地完成语音转录、说话人分离和时间对齐。
- 理解静态课件、板书、图表和公式，并关联到相关的课堂讲解。
- 生成包含课堂速览、知识点、作业和英语词汇的 AI笔记。用户可以回听原始录音、查看课件证据并纠错。
- 支持按课程管理历史课堂与待办任务，从笔记直接发起本地答疑，或在用户授权后按需使用云端 AI。

采用 Tauri 2、Rust、React、TypeScript 和独立的 Python AI Worker，使用 SQLite 和本机文件保存课堂数据。

## 项目位置

- 项目总目录为 `D:\01_MyProjects\AI Classroom`。
- 代码工作区为 `D:\01_MyProjects\AI Classroom\AI Classroom-workspace`。
- 本机运行数据目录为 `D:\01_MyProjects\AI Classroom\AI Classroom Data`。

完整目录规范及按需创建规则见 [AGENTS.md](AGENTS.md)。

## 当前状态

当前交付 V1 功能验收候选版 **V1.0-rc1**。课堂管理、资料导入、持久化处理队列、笔记与任务、证据回听、人工修订、导出及答疑通过 Windows 桌面入口提供。模型权重由用户单独配置。详见[验收与模型下载](docs/product/验收与模型下载.md)。

## 云端 LLM

在「设置」选择 DeepSeek、OpenCode Console 或 OpenAI，填写有权使用的模型 ID，保存对应 API Key。点击「发送测试问题验证 API」可用一个简短问题检查账户权限。密钥分服务保存在 Windows 凭据管理器，兼容 v0.9.0 的 OpenAI 密钥。

开启「课堂整理与笔记使用云端模型」，即可跳过 Ollama 和 Qwen3.5 下载。确认一节课的发送范围后，应用按阶段发送转录片段、课件页面与提取结果，生成阅读版、知识点、作业及整课摘要。答疑可独立切换。课件及带图答疑需要模型支持图片，课堂处理需要模型能返回 JSON。本机继续承担录音转写、对齐和说话人分离。

服务接口见 [DeepSeek](https://api-docs.deepseek.com/)、[OpenCode Console](https://opencode.ai/docs/console/models/) 和 [OpenAI Responses](https://platform.openai.com/docs/api-reference/responses)。OpenCode 使用 Console API Key 和可供第三方客户端调用的模型。

## OpenCode Go

已订阅 Go 时，在「设置」选 **OpenCode Go**。用 v0.9.1 保存过 Go Key 的用户可以勾选「在 Go 中使用之前保存的 OpenCode Key」。点击「验证 Go 订阅并查看用量」查询 5 小时、每周与每月额度。该操作只读取用量。再用「发送测试问题验证 API」检查选定模型能否返回文本。该请求计入模型用量。

默认模型为 `deepseek-v4.1-flash`，可选择 Go 模型或填写模型 ID，支持粘贴带 `opencode-go/` 前缀的名称。模型接口可由应用自动选择，也可手动指定。订阅、模型或区域访问问题请参阅 [OpenCode Go 文档](https://opencode.ai/docs/console/go/)。

## Windows 原位升级

关闭应用后，运行与已安装版本匹配的增量包。V1.0-rc1 提供从 v0.9.2、v0.9.3 和 v0.9.4 原位升级的增量包。它沿用 Windows 记录的安装位置，复用 SHA-256 匹配的文件，保留课堂资料、模型和设置。

安装包发布在 [GitHub Releases](https://github.com/Jimqiu1003/AI-Classroom/releases)。首次安装用完整包。若安装版本或文件不匹配，关闭应用后用完整包进入原位更新模式。在 PowerShell 里将当前目录切换到安装包所在的目录后执行：

```powershell
& '.\AI-Classroom-Companion_1.0.0-rc.1_x64-setup.exe' /UPDATE /P
```

发布时先构建完整包，再将生成的 Tauri NSIS 模板、当版完整包和保留的旧版完整包交给 `scripts/release/build-delta.py`。通过 `--baseline` 可指定多个旧版本，该脚本省略所有基线都已有且内容一致的资源。运行 `python scripts/release/build-delta.py --help` 查看工具和路径参数。

## 代码入口

- `apps/desktop/src/` 提供课堂、任务、答疑和设置界面。
- `apps/desktop/src-tauri/src/main.rs` 注册桌面命令，`jobs.rs` 处理队列、阶段进度和任务恢复，`worker.rs` 负责启动 Python 和读取结果。
- `crates/storage/` 保存课堂记录和导入的资料，`workers/ai/` 提供本地音频和云端模型适配。
- `tests/` 保存合成资料测试，GitHub Actions 在 Windows 上执行 Worker 测试和安装包构建。

## 本地构建

在具备 Windows x64 MSVC、Windows SDK、Rust stable、Node.js 和 WebView2 的环境中，从代码根目录执行以下命令。若终端找不到链接器，请使用 x64 Native Tools Command Prompt。

```powershell
cd apps/desktop
npm ci
npm run tauri build
```

安装包位于 `apps/desktop/src-tauri/target/release/bundle/nsis/`。构建脚本获取带哈希校验的 Windows 嵌入式 Python。应用优先使用数据目录中的 `models/worker-env/Scripts/python.exe`，也支持用 `CLASSROOM_PYTHON` 指定解释器。开发运行前先执行 `scripts/release/prepare-runtime.ps1` 准备基础解释器。

## 验证记录

2026-11-24 在 Windows 本机完成 TypeScript 检查、Vite 构建、Rust release 编译和 NSIS 打包。6 项 Worker 检查通过，包含 90 分钟合成音频分段完整性、PDF 页码与预览、错误来源拦截和人工修订输入。桌面端到端测试在独立临时资料库运行，覆盖原生文件选择、SQLite、回听、缺模型失败、从检查点继续、修订后重算及删除课堂时保留外部原件。从安装包解出的程序也通过同一测试。模型响应使用本地测试替身。

真实录音识别准确率、GPU 显存、说话人区分、PPTX/HEIC 实际材料保真、真实云端答疑、安装向导及用户学习体验均待验收。
