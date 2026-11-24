# ADR-0002：Rust 桌面核心 + 独立 Python AI Worker

- 状态：Accepted
- 日期：2026-11-24

## 背景
桌面应用需要稳定管理文件、SQLite、任务生命周期和 Windows 集成；AI 模型生态主要依赖 PyTorch、CUDA 及 Python 工具链。将整个应用写成 Python 会扩大桌面核心与模型环境的耦合；强行将全部 AI 推理改写为 Rust 则不符合现有生态和交付目标。

## 决策
使用 Tauri 2 + Rust 作为桌面业务核心，React/TypeScript 作为 UI，独立 Python Worker 负责模型相关处理。通过受版本控制的数据契约通信。

## 后果
- Rust 负责调度、存储、文件边界和 Worker 生命周期。
- Python 负责 ASR、diarization、alignment、视觉/文档和 LLM 工作。
- 不为 V1 增加无必要的 FastAPI 服务层或微服务。
- Worker 协议必须有 schema version、错误处理和测试。
- 模型运行环境与桌面应用升级策略分离。
