# 架构决策记录（ADR）

本目录记录影响产品边界、技术栈、数据和模型策略的重要决策。

| ADR | 决策 | 状态 |
|---|---|---|
| [ADR-0001](ADR-0001-windows-first-local-first.md) | V1 Windows-first、local-first | Accepted |
| [ADR-0002](ADR-0002-rust-python-worker.md) | Rust 桌面核心 + 独立 Python AI Worker | Accepted |
| [ADR-0003](ADR-0003-immutable-sources-and-evidence.md) | 原始资料不可变，AI 结论可追溯 | Accepted |
| [ADR-0004](ADR-0004-model-selection-by-benchmark.md) | 模型选择由真实课堂基准决定 | Accepted；模型版本待 Gate 0 |
| [ADR-0005](ADR-0005-sqlite-and-filesystem.md) | SQLite 元数据 + 文件系统媒体存储 | Accepted |

新增或修改 ADR 时，更新本索引。若决策被替代，保留原记录并说明替代 ADR，不要静默删除历史决策。
