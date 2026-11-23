# AI Classroom Companion 项目约定

## 项目范围

V1 交付 Windows 11 x64 上的个人课堂学习伴侣。用户课后导入 60–90 分钟的英文课堂录音，以及可选的 PPT、PDF 和板书照片。应用在本机完成音频转录、说话人分离、静态资料理解和课堂分析，生成可追溯的双语 AI笔记与任务。复杂问题可在用户查看发送范围并授权后使用云端 AI。

桌面端采用 Tauri 2、Rust、React、TypeScript 和 Vite。Rust 负责业务、SQLite、文件存储和持久化任务调度，独立 Python Worker 负责 AI 处理。模型和量化配置以 Gate 0 的真实课堂样本与目标电脑实测为准。

## 建目录与文件的规则

- 以下目录树是文件归属规范。开始一项实际工作时，只创建本次交付需要的文件及其上级目录。例如，编写产品文档时按需创建 `docs/product/`，开发桌面端时按需创建 `apps/desktop/`。
- 创建前检查实际路径和已有同用途文件，优先复用。不要预建后续阶段的目录、空目录、占位文件或 `.gitkeep`。目录树中标出的清单、配置和许可证也在对应工作需要时添加。
- 项目总目录为 `D:\01_MyProjects\AI Classroom`。源码、项目文档和开发脚本放在 `AI Classroom-workspace`。本机课堂数据使用已存在的兄弟目录 `AI Classroom Data`，不要再为同一用途建立一个 `AIClassroomData`。
- 发布版默认使用 Windows 用户应用数据目录，并允许用户指定存储位置。源码使用配置解析运行数据路径，避免写死开发机盘符。

## 代码工作区

```text
AI Classroom-workspace/
├── apps/
│   └── desktop/                   # Windows 桌面应用
│       ├── src/                   # React / TypeScript
│       ├── src-tauri/             # Tauri 入口与配置
│       ├── package.json
│       └── vite.config.ts
├── crates/
│   ├── app-core/                  # Rust 课堂业务逻辑
│   ├── storage/                   # SQLite 与文件存储
│   ├── scheduler/                 # 持久化任务、检查点与 GPU 调度
│   ├── providers/                 # 本地和云端模型适配器
│   └── contracts/                 # 应用与 AI Worker 的数据契约
├── workers/
│   └── ai/
│       ├── src/classroom_ai/
│       │   ├── audio/
│       │   ├── asr/
│       │   ├── diarization/
│       │   ├── alignment/
│       │   ├── documents/
│       │   └── evaluation/
│       ├── pyproject.toml
│       └── uv.lock
├── prompts/
│   ├── transcript-cleanup/
│   ├── lesson-extraction/
│   ├── multimodal-analysis/
│   └── notes-generation/
├── tests/
│   ├── fixtures/                  # 合成或获准提交的测试样本
│   ├── integration/
│   ├── e2e/
│   └── benchmarks/                # 基准测试代码与配置
├── docs/
│   ├── product/
│   ├── architecture/
│   ├── decisions/
│   ├── api-contracts/
│   └── testing/
├── scripts/
│   ├── dev/
│   ├── benchmark/
│   └── release/
├── .github/
│   ├── workflows/
│   ├── ISSUE_TEMPLATE/
│   └── PULL_REQUEST_TEMPLATE.md
├── AGENTS.md
├── README.md
├── Cargo.toml
├── LICENSE
└── .gitignore
```

## 本机运行数据

```text
D:\01_MyProjects\AI Classroom\
├── AI Classroom-workspace/        # 代码工作区
└── AI Classroom Data/             # 工作区外的本机数据目录
    ├── database/
    │   └── classroom.db           # 课程、课堂、任务、索引与处理状态
    ├── assets/
    │   ├── audio/                 # 原始录音
    │   ├── slides/                # 原始 PPTX、PDF 等课件
    │   └── images/                # 原始板书及其他图片
    ├── derived/
    │   ├── transcripts/           # 原始 ASR、整理版与人工修订
    │   ├── diarization/           # 说话人分离结果
    │   ├── alignment/             # 时间对齐结果
    │   ├── visual-analysis/       # 课件和板书分析
    │   └── notes/                 # AI笔记及版本
    ├── models/                    # 模型权重和版本信息
    ├── cache/                     # 可重新生成的临时数据
    ├── exports/                   # 用户导出的文件
    ├── logs/                      # 运行与故障日志
    └── backups/                   # 本机备份
```

真实课堂录音、课件、学生资料、运行数据库、模型权重、原始基准样本和本机测试输出留在工作区外。仓库中的测试样本须为合成内容或获准提交的非敏感资料。云端 API 凭据使用 Windows 安全凭据存储。

## 开发与验证

- 从 Gate 0 的模型与硬件基准开始。记录使用的模型版本、参数、样本范围、质量指标、耗时和显存峰值。明确区分目标与实测结果。
- 保留原件和原始转录。笔记中的重要知识点和课堂要求应能定位到音频时间、课件页码或图片区域。标明不确定与冲突的内容，重跑处理时保留用户已确认的修订。
- 采用 Monorepo。建立 Git 开发流程后，以稳定的 `main` 和短期功能分支协作，每个 PR 聚焦一个模块或接口变更。验证范围应覆盖本次改动的实际使用路径。
