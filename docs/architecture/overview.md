# AI Classroom Companion — 架构总览

- 状态：V1 技术基线；细节以当前代码为准
- 平台：Windows 11 x64
- 原则：本地优先、模块化单体、可替换模型、证据可追溯

每节课堂在队列里保留一个待处理标记。阶段顺序、检查点和各次执行记录分别由工作流与执行账本维护。全本地、混合及全云端沿用同一调度模型，详见 [Issue #21](https://github.com/Jimqiu1003/AI-Classroom/issues/21) 和 [处理方式与准备步骤](../product/验收与模型下载.md#三种课堂处理方式)。

## 1. 架构目标

V1 是单用户 Windows 桌面应用，不需要微服务或云端自建后端。桌面业务由 Rust 协调，AI 模型由独立 Python Worker 承载，数据保存在 SQLite 和本地文件系统。云端 AI 仅通过显式授权的 Provider Adapter 调用。

## 2. 逻辑组件

```mermaid
flowchart TD
    UI["React + TypeScript UI"] <--> TAURI["Tauri 2 / Rust Core"]
    TAURI <--> DB["SQLite"]
    TAURI <--> FS["Local File Store"]
    TAURI <--> JOB["Persistent Job Scheduler"]
    JOB <--> WORKER["Python AI Worker"]
    WORKER <--> AUDIO["ASR / Diarization / Alignment"]
    WORKER <--> VISION["PPT / PDF / Image Processing"]
    WORKER <--> LOCAL["Local LLM Runtime"]
    TAURI <--> CLOUD["Cloud Provider Adapter"]
    CLOUD --> API["Authorized Cloud AI"]
```

## 3. 组件职责

### React / TypeScript
- 课程、课堂、任务和 AI笔记界面。
- 音频时间轴、证据回听、人工修订。
- 模型设置、云端发送范围确认和状态展示。
- 不直接保存 API Key，不直接操作模型权重，不绕过 Rust 数据边界。

### Tauri / Rust
- 桌面命令和应用生命周期。
- 课堂业务协调、文件导入和安全路径处理。
- SQLite 访问、任务持久化、阶段状态和恢复。
- 启动/管理 Python Worker，校验其输入输出。
- 将任务进度和结果安全地通知前端。
- **原生录音**：设备枚举、PCM 采集、流式 WAV 写入、崩溃恢复（见 `native-recording-adr.md`）。
  录音全程不依赖 AI 侧任何组件——不调 ASR、不调 LLM、不占 GPU、不等 Worker。

### Python AI Worker
- 音频解码/切片和 ASR。
- 说话人分离与时间轴融合。
- Forced Alignment。
- PPTX/PDF/图片解析与渲染。
- 本地 LLM 调用、文本整理、课堂信息提取和笔记生成。
- 输出结构化结果和可定位证据，不直接修改原始资料。

### SQLite + 文件系统
- SQLite 保存课程、课堂、任务状态、索引、修订元数据和模型运行元数据。
- 文件系统保存原始音频/课件、派生转录、图片渲染、笔记和导出。
- 通过稳定 ID、相对路径和 SHA-256 建立关联。
- 原始资料和派生结果分层保存。

### Cloud Provider Adapter
- 隔离不同服务商 API 的请求/响应差异。
- 在调用前检查用户授权范围。
- 记录请求元数据和服务返回的用量信息（若可用）。
- 不记录密钥和不必要的敏感正文。

## 4. 课堂处理流水线

```mermaid
flowchart TD
    M["麦克风录音"] --> N["recording-staging/<br/>.wav + .json"]
    N --> B
    A["导入音频 / 可选课件"] --> B["文件校验、Hash、元数据"]
    B --> C["创建持久化 Job"]
    C --> D["音频标准化与分段"]
    D --> E["ASR"]
    D --> F["Speaker Diarization"]
    E --> G["时间轴融合 / Forced Alignment"]
    F --> G
    G --> H["原始转录与证据索引"]
    H --> I["保真文本整理"]
    P["PPT / PDF / 图片"] --> Q["文本提取 / 页面渲染"]
    Q --> R["视觉理解与页面索引"]
    I --> S["课堂知识 / 作业 / 词汇提取"]
    R --> S
    S --> T["来源校验与人工确认"]
    T --> U["双语 AI笔记 / 任务"]
```

录音走的是和导入**完全相同**的入口：录音产出的是一个校验合格的 WAV，之后由
`classroom_storage::import_files` 建课堂。录音模块不认识 Job Scheduler，也不碰
Schema——它到"一个文件"为止。

具体模型顺序、切片策略、采样率和上下文重叠属于实现参数，必须通过真实录音测试确定。不得在图中把候选模型视为已通过验收。

## 5. 长任务与 GPU 调度

- 用户一次导入整节课；内部按可恢复阶段执行。
- 每阶段写入持久化状态和结果检查点。
- 已成功阶段在输入与配置未变化时可复用。
- 失败阶段可重试；不得重复覆盖人工修订。
- 默认串行执行高显存模型；轻量 CPU 文件解析可并行。
- 阶段内复用模型，阶段间按资源策略卸载。
- OOM 时保存已完成阶段、记录错误并提供重试/资源降级选项。
- 任何降级都应记录模型和参数变化。

## 6. 进程通信

当前 RC1 通过 Rust 启动 Python Worker，并由 Rust 读取 Worker 结果。修改通信方式前，先检查现有 `worker.rs` 与 Worker 实现。

通信契约应满足：
- 每个请求有 `job_id`、`stage`、`schema_version` 和输入引用。
- 标准输出仅输出机器可解析的协议消息；诊断日志写标准错误或日志系统。
- Worker 不得自行决定任意文件路径；输入/输出路径由 Rust 分配并校验。
- 响应包含状态、结果引用、错误代码和可恢复信息。
- 对未知字段、错误版本和非法路径安全失败。

以上为目标约束；当前协议字段需从代码确认后再冻结。

## 7. 当前实现与目标结构

不要因为目标逻辑图而重构 RC1。当前已知代码入口包括：
- `apps/desktop/src/`
- `apps/desktop/src-tauri/src/main.rs`
- `apps/desktop/src-tauri/src/jobs.rs`
- `apps/desktop/src-tauri/src/worker.rs`
- `crates/storage/`
- `workers/ai/`

未来可按职责拆分 `app-core`、`scheduler`、`providers`、`contracts` 等 crate，但必须有具体收益、独立任务和迁移测试。不存在的目录不应提前创建。

## 8. 主要风险

| 风险 | 缓解措施 |
|---|---|
| 8GB VRAM 模型冲突 | GPU 串行调度、阶段级模型生命周期、峰值监控 |
| 60–90 分钟任务中断 | 持久化检查点、幂等阶段、恢复测试 |
| ASR/说话人误差 | 真实 Ground Truth、人工确认、疑难片段复核 |
| 文本清理改写原意 | 原始文本不可变、证据回听、低置信度标记 |
| 课件公式识别错误 | 原页预览、区域引用、人工核对 |
| 云端隐私泄露 | 明确授权、最小化发送、密钥安全存储 |
| 模型升级导致结果变化 | 模型/Prompt/参数版本记录和回归测试 |
