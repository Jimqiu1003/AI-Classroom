# 开发、GitHub 与 Agent 协作工作流

## 1. 工作原则

- 单仓库 Monorepo。
- 稳定 `main` + 短期功能分支。
- 每个 PR 聚焦一个功能、缺陷或接口变更。
- 优先小步交付和可回滚变更。
- 先检查现有实现，不按理想目录树强行搬迁。
- Agent 的输出必须附带实际测试证据。

## 2. 开发前检查

```powershell
git status --short
git branch --show-current
git log -5 --oneline
```

确认工作区没有用户未提交改动。若有，先识别归属，不得覆盖或清理。

阅读相关文件和调用链；不要只凭 README 或目录树猜测实现。

## 3. 分支建议

- `feat/<short-name>`：功能。
- `fix/<short-name>`：缺陷。
- `test/<short-name>`：测试和基准。
- `docs/<short-name>`：文档。
- `refactor/<short-name>`：经批准的结构重构。

不要长期维护与 `main` 大幅分叉的个人分支。大重构先拆成可独立验证的 PR。

## 4. Issue 模板

每个 Issue 应包含：
- 背景/用户问题。
- 当前行为（附代码路径或截图/日志）。
- 预期行为。
- 范围内事项。
- 明确不做事项。
- 验收条件。
- 数据兼容/隐私/性能影响。
- 依赖和阻塞项。

## 5. PR 模板

PR 应说明：
1. 变更目的。
2. 主要修改文件。
3. 设计选择。
4. 运行的测试命令及真实结果。
5. 未运行的测试及原因。
6. 数据库/Worker 协议/API 兼容性。
7. 隐私、密钥、文件路径和用户数据影响。
8. 风险、回滚方式和后续工作。

不得只写“测试通过”；应写出执行了什么测试。没有运行的测试标记 NOT RUN。

## 6. 建议检查命令

按实际项目脚本调整，不得假设所有命令当前均存在：

```powershell
# 前端
cd apps/desktop
npm ci
npm run

# Rust
cd src-tauri
cargo fmt --check
cargo clippy --all-targets --all-features
cargo test

# Python Worker（从 workers/ai 目录按当前 pyproject 配置运行）
uv run ruff check .
uv run pytest
```

实际命令以 `package.json`、`Cargo.toml`、`pyproject.toml` 和 CI Workflow 为准。

## 7. 测试选择

- 纯逻辑变更：对应单元测试。
- Worker 输入输出或数据契约：Rust/Python 双端契约测试。
- 文件导入、任务队列、恢复：集成测试。
- 用户可见流程：Windows E2E。
- 模型或 Prompt 变化：固定样本回归。
- ASR/diarization/LLM 变更：真实模型基准；模拟测试不能替代。
- 发布变更：干净 Windows 安装、原位升级、数据保留和恢复测试。

## 8. Agent 分工

多个 Agent 可按模块分工，但不得同时无协调地修改相同核心文件或公共契约。

- Desktop：UI/Tauri 交互。
- Rust Core/Storage：业务、任务和数据。
- AI Worker：音频、视觉、模型推理。
- QA：测试和基准。
- Architecture：接口、迁移和 ADR 审查。

公共接口变更先提出契约变更，再由相关模块同步实现。合并前必须在同一分支验证完整调用链。

## 9. 版本与发布

- 版本号、Git Tag、GitHub Release 和安装包必须一致。
- RC 发布记录完整 Commit SHA。
- 完整安装包与增量包分别验证。
- 增量包必须匹配已知基线；不匹配时使用完整包。
- 发布前确认没有把真实课堂数据、密钥、模型权重或本机日志打进安装包。
- 保留上一稳定版本安装包和数据库备份恢复方案。

### 统一 Windows 安装与升级包

使用 `./scripts/release/build-windows.ps1` 生成对用户交付的单个 x64 EXE。构建脚本复用 Tauri 生成的完整包模板，分发文件默认在 `apps/desktop/src-tauri/target/release/distribution`。脚本也可接受 `-Output` 指定新文件路径。

安装器读取 Windows 中同一产品的安装登记。有旧程序时复用原路径进入原位升级，程序在运行时提示先处理完任务并关闭。没有旧程序时进入正常安装流程。正式包继续使用 `local.jim.aiclassroom`，启动沿用现有课堂库配置，并在数据库迁移前生成独立快照。日常交付使用一个完整包。历史增量脚本保留供已知基线的内部验证。

### Windows 程序槽验证

NSIS 安装目录的 `updater` 包含离线候选验证、暂存和启动脚本。更新根目录保存程序槽和启动记录，课堂库使用单独的目录。暂存需要可信公钥、签名清单和 SQLite 独立快照。候选只有在重新核对文件并完成嵌入式运行时与迁移自检后，才取得可激活凭据。

首次登记使用 `launch-classroom.ps1 -Action Initialize` 关联已通过验证的槽和现有课堂库。接管旧程序时填入 `-LegacyExecutable`。后续用 `-Action Activate`、`-Action Launch` 或 `-Action Rollback`。切换要求前一个程序已经退出、无排队课堂任务，且签名清单的数据兼容标识 `data_contract` 与 SQLite schema 一致。启动器在受管桌面窗口运行期间保有更新锁。兼容回滚重新使用当前课堂库，升级后生成的记录和素材可继续读取。跨数据契约或 schema 的迁移采用独立验收和前向修复。

本机可用同一套 Windows 程序文件执行合成数据流程：

```powershell
./tests/integration/update-slots.ps1 -BuildDirectory ./apps/desktop/src-tauri/target/debug
```

测试用临时私钥和合成库覆盖激活、窗口启动、更新锁、损坏后的兼容回滚以及人工记录与素材保留。安装尚未登记程序槽时，NSIS 快捷方式打开内置程序。要用同一个快捷方式启动受管程序，将安装目录的 `updater` 用作更新根，把获授权的公钥放到 `updater/trusted-public.xml`，登记时将 `-LegacyExecutable` 指向安装程序入口。正式发行仍需配置正式信任根并验证 RC1/RC2 的接管。
