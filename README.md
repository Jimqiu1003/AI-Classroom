# AI Classroom Companion

AI Classroom Companion（AI 课堂学习伴侣）是一款规划中的 Windows 学习应用。它将课后导入的英文课堂录音、PPT、PDF 和板书照片整理为可查证的双语 **AI笔记**，帮助学生理解老师的讲解、核对作业并复习专业英语。

## V1 目标

- 导入 60–90 分钟的课堂录音，在本地完成语音转录、说话人分离和时间对齐。
- 理解静态课件、板书、图表和公式，并关联到相关的课堂讲解。
- 生成包含课堂速览、知识点、作业和英语词汇的 AI笔记。用户可以回听原始录音、查看课件证据并纠错。
- 支持按课程管理历史课堂与待办任务，从笔记直接发起本地答疑，或在用户授权后按需使用云端 AI。

计划采用 Tauri 2、Rust、React、TypeScript 和独立的 Python AI Worker，使用 SQLite 和本机文件保存课堂数据。

## 项目位置

- 项目总目录为 `D:\01_MyProjects\AI Classroom`。
- 代码工作区为 `D:\01_MyProjects\AI Classroom\AI Classroom-workspace`。
- 本机运行数据目录为 `D:\01_MyProjects\AI Classroom\AI Classroom Data`。

完整目录规范及按需创建规则见 [AGENTS.md](AGENTS.md)。

## 当前状态

当前交付 V1 功能验收候选版 **0.9.0**。课堂管理、资料导入、持久化处理队列、笔记与任务、证据回听、人工修订、导出及答疑通过 Windows 桌面入口提供。模型权重由用户单独配置。详见[验收与模型下载](docs/product/验收与模型下载.md)。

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
