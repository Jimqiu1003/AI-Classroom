# 数据契约与生命周期

- 状态：目标契约草案
- 重要说明：本文定义 V1 需要保持的语义，不声称当前 SQLite JSON 或 Worker 协议已经完全采用这些字段。改动前必须检查 RC1 现有结构并设计兼容迁移。

## 1. 设计原则

1. 原始资料不可变；派生内容可版本化。
2. 每个派生结果可追溯到输入资料、处理任务、模型和 Prompt。
3. 关键结论必须关联来源证据或标记为待确认。
4. 用户修订优先于后续自动重跑。
5. 所有跨进程消息有 schema version。
6. 数据库只保存结构化元数据和索引；大型媒体文件放文件系统。
7. 数据库迁移必须可备份、可验证、可恢复。

## 2. 核心实体

| 实体 | 主要职责 | 关系 |
|---|---|---|
| Course | 学科/课程 | 包含多个 Session |
| Session | 一次课堂 | 关联 Assets、Jobs、Transcript、Notes |
| Asset | 原始音频/课件/图片 | 具有 Hash、类型和存储路径 |
| Job | 一次处理任务 | 关联 Session、阶段和运行记录 |
| TranscriptSegment | 一段转录 | 关联 Asset、Speaker 和时间区间 |
| Speaker | 匿名说话人 | 可由用户确认角色 |
| TranscriptRevision | 清理版或人工修订版 | 来源于原始转录版本 |
| VisualElement | 课件页/图像区域/公式 | 关联 Asset 和页码/区域 |
| EvidenceLink | 笔记结论的来源 | 指向音频或视觉证据 |
| KnowledgeItem | 知识点/术语/课堂结论 | 关联 EvidenceLink |
| TaskItem | 作业、截止日期或课堂要求 | 关联 EvidenceLink |
| VocabularyItem | 英语词汇 | 可关联课堂语境证据 |
| NoteRevision | AI笔记版本 | 关联输入修订和生成任务 |
| ModelRun | 模型运行元数据 | 关联模型、参数、Prompt、输入和输出 |

## 3. 时间与音频片段

所有音频时间统一使用原始音频起点为基准的秒数（浮点或毫秒整数，具体以现有实现统一后冻结）。

建议的转录片段语义：

```json
{
  "schema_version": 1,
  "segment_id": "seg_...",
  "asset_id": "asset_...",
  "start_ms": 12500,
  "end_ms": 16800,
  "text": "Find the critical points of the function.",
  "speaker_id": "speaker_1",
  "speaker_status": "unconfirmed",
  "confidence": null,
  "source": "asr",
  "revision_id": "transcript_raw_..."
}
```

字段含义：
- `segment_id`：稳定片段 ID。
- `asset_id`：原始音频引用。
- `start_ms` / `end_ms`：相对于原始音频的时间。
- `text`：当前版本文本。
- `speaker_id`：匿名 Speaker 引用，可为空。
- `speaker_status`：unconfirmed / user_confirmed / uncertain 等受控状态。
- `confidence`：仅当模型真实提供且语义明确时填写；不得用主观猜测伪造。
- `source`：asr / human_edit / imported 等来源。
- `revision_id`：所属转录版本。

该示例是目标契约，不代表当前数据库字段名称。

## 4. 说话人语义

- 模型首先输出匿名 `speaker_id`，例如 `speaker_1`。
- `display_role` 可为空或为用户确认的 Teacher / Student / Other。
- 匿名聚类与现实身份是两回事。
- 不允许将文本语义分类结果冒充声学 diarization。
- 重叠发言可有多个 speaker 区间；转录主归属不确定时应标记。
- V1 不要求跨课程声纹识别。

## 5. 证据引用

建议统一证据结构：

```json
{
  "evidence_id": "ev_...",
  "kind": "audio",
  "asset_id": "asset_...",
  "start_ms": 12500,
  "end_ms": 16800,
  "page_number": null,
  "region": null,
  "quote": "Find the critical points...",
  "verification": "model_proposed"
}
```

`kind` 可为 `audio`、`document_page`、`image_region` 或 `human_note`。音频证据使用时间区间；PDF/PPT 使用页码或幻灯片编号；图像证据可使用归一化区域坐标。`verification` 应区分模型建议、用户确认和冲突/待确认。

重要 KnowledgeItem、TaskItem 和 VocabularyItem 应引用一个或多个 EvidenceLink。若没有证据，必须显式标记为 `unverified`，不能伪装成教师要求。

## 6. Job 与阶段状态

建议状态：
- Job：queued / running / paused / failed / cancelled / completed。
- Stage：pending / running / succeeded / failed / skipped。
- 每个 Stage 保存输入版本、配置 Hash、输出引用、开始/结束时间、错误码和重试次数。
- 只有输入 Hash 与相关配置相同，且输出校验通过，才允许复用已完成阶段。
- 失败恢复不得覆盖人工确认的转录或笔记。
- 重试应幂等；重复提交同一输入不能产生重复课堂或破坏已有结果。

## 7. ModelRun 与可复现性

建议记录：
- `provider`、`model_id`、模型 Revision 或权重 Hash。
- 量化类型、推理参数、设备信息。
- Prompt ID / Prompt 版本 / Prompt Hash。
- Worker 版本、应用版本、输入 Asset Hash。
- 输出版本或结果 Hash。
- 开始时间、耗时、状态和错误摘要。
- Token/费用：仅记录服务商实际返回的数据；未返回时为 null/unavailable。

## 8. 文件存储与 Hash

当前本机数据根目录为：

`D:\01_MyProjects\AI Classroom\AI Classroom Data`

建议逻辑分区：
- `assets/audio/`：原始录音。
- `assets/slides/`：原始 PPT/PDF。
- `assets/images/`：原始图片。
- `derived/transcripts/`、`diarization/`、`alignment/`、`visual-analysis/`、`notes/`：派生结果。
- `models/`：模型权重及版本元数据。
- `cache/`：可重新生成临时文件。
- `exports/`、`logs/`、`backups/`：导出、日志和备份。

每个 Asset 应保存内容 Hash、大小、MIME/格式、导入时间和相对路径。不要将用户绝对路径当作跨机器稳定 ID。

## 9. Schema 与迁移规则

- 数据库必须有明确 Schema Version。
- 迁移脚本应可重复验证，且有前置备份。
- 迁移失败必须回滚或恢复到可打开状态。
- 不得通过删除数据库文件来“修复”升级问题。
- 旧版本 JSON 结果应保留兼容读取，除非有经过测试的迁移。
- 任何 Worker 消息字段变更都要同步更新 Rust、Python 和测试。
- 本文契约与当前实现不一致时，先记录差异，再以单独 ADR/Issue 批准迁移；不要一次性重写全部数据层。
