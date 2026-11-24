# AI Classroom Companion

AI Classroom Companion（AI 课堂学习伴侣）是一款 Windows 学习应用。用户课后导入英文课堂录音，以及可选的 PPT、PDF 和板书照片，应用将资料整理为可查证的双语 **AI笔记**，帮助学生理解老师讲解、核对课堂要求与作业，并复习专业英语。

## V1.0 目标

- 导入约 60–90 分钟课堂录音，在本机完成语音转录、说话人分离和时间对齐。
- 理解静态课件、板书、图表和公式，并关联到相关课堂讲解。
- 生成课堂速览、知识点、作业/要求和英语词汇等 AI笔记。
- 允许用户回听原始录音、查看课件证据、修订转录与说话人并纠正笔记。
- 支持按课程管理历史课堂和待办任务。
- 支持本地答疑；云端 AI 仅在用户查看发送范围并明确授权后使用。

## V1.0 范围与非目标

**V1.0：**
- Windows 11 x64 桌面应用。
- 课后导入录音笔文件；MP3、WAV、M4A 为优先格式，其他格式以实际解码测试为准。
- 静态 PPT、PDF、图片和板书材料。
- 本地 AI 处理与用户授权的云端 AI。
- 可追溯 AI笔记、人工修订、任务管理和导出。

**不属于 V1.0：**
- 实时课堂录音或实时转写。
- 实时视频/屏幕理解。
- macOS、iOS、Android 客户端。
- 多用户云端协作或在线课堂平台集成。
- 未经用户确认的自动云端上传。

## 技术架构

当前技术基线：
- Tauri 2、Rust、React、TypeScript、Vite。
- 独立 Python AI Worker。
- SQLite + 本机文件存储。
- 本地模型与云端 Provider Adapter。

Rust 负责桌面业务协调、任务和存储；Python Worker 负责模型相关处理。模型名称、量化配置和 GPU 执行策略以真实课堂样本与目标电脑实测为准。

## 当前版本状态

本分支的 Windows x64 构建版本为 **1.0.0**，以 V1.0-rc2 为兼容基线。构建和发行验收见[桌面设计文档](docs/design/README.md)。

- 课堂笔记按主题组织并优先展示作业。知识点可直接发起答疑或复制精选上下文。
- 转录支持阅读版、原始识别和人工修订，来源仍可定位到录音时间或课件页码。
- 处理中心显示阶段和可测的转写进度，课堂支持归档及恢复。
- 更新生成中仍可读上一版笔记。作业与课堂共用同一份状态视图，存储路径在重启前可以确认或撤销。

**已知待验收项：**
- 真实课堂录音的 ASR 准确率和专业术语表现。
- 目标 GPU 上的显存峰值、稳定性与完整处理时间。
- 说话人区分和教师归属准确率。
- PPTX、HEIC 及真实板书材料的保真度。
- 真实云端 Provider 调用与用量记录。
- 未预装运行环境的 Windows 安装体验，以及完整一小时课堂的复习效果。

合成数据测试、模拟模型测试和真实课堂验收是不同层级，不能互相替代。详细状态见 [V1.0 验收标准](docs/product/acceptance.md)。

## 项目位置

默认开发机路径：
- 项目总目录：`D:\01_MyProjects\AI Classroom`
- 代码工作区：`D:\01_MyProjects\AI Classroom\AI Classroom-workspace`
- 本机运行数据：`D:\01_MyProjects\AI Classroom\AI Classroom Data`
- 安装与验收环境：`D:\01_MyProjects\AI Classroom\AI Classroom Lab`

完整目录规范见 [AGENTS.md](AGENTS.md)。源码不得依赖上述开发机绝对路径；发布版数据位置应由应用配置解析。

## 安装与模型配置

使用已通过验收且附有 SHA-256 校验文件的 Windows x64 安装包。旧版本和回退用的 RC2 文件见 [V1.0-rc2 发布页](https://github.com/Jimqiu1003/AI-Classroom/releases/tag/V1.0-rc2)。

- 本分支生成完整 NSIS 安装器，名称含 `1.0.0` 和 `x64-setup`。
- 原位更新前，等待课堂任务完成，关闭应用并备份配置和课堂库。使用验收报告中列出的完整安装器：

```powershell
& '.\AI-Classroom-Companion_1.0.0_x64-setup.exe' /UPDATE /P
```

原位升级沿用已有安装位置。课堂数据和模型存放于独立数据目录。模型和 GPU Worker 环境需单独配置，见 [验收与模型下载](docs/product/验收与模型下载.md) 和 [云端 Provider 与隐私规则](docs/product/cloud-providers.md)。

模型文件、CUDA/PyTorch 兼容性和访问许可可能随版本变化。下载前核对官方模型卡、许可证和文件校验信息；不要从不可信镜像获取可执行文件或模型权重。

## 云端 AI

当前项目说明列出的 Provider 包括 DeepSeek、OpenCode Console、OpenCode Go 和 OpenAI。实际可用模型、端点、订阅权益和接口兼容性以服务商当前文档及用户账号为准。

- API Key 通过 Windows 凭据管理器保存。
- 用户必须确认本次发送范围。
- 默认只发送完成任务所需的最小资料。
- 不应默认上传整节原始录音或整套课件。
- Provider 详细配置与隐私规则见 [cloud-providers.md](docs/product/cloud-providers.md)。

## 本地构建

在具备 Windows x64 MSVC、Windows SDK、Rust stable、Node.js 和 WebView2 的环境中，从代码根目录执行：

```powershell
cd apps/desktop
npm ci
npm run tauri build
```

安装包位置以当前 Tauri 构建配置为准。当前项目说明记录的 NSIS 输出目录为：

`apps/desktop/src-tauri/target/release/bundle/nsis/`

构建脚本和 Worker Runtime 准备方式可能随版本调整；开始构建前先阅读仓库中的脚本和对应文档。若终端找不到链接器，请使用 x64 Native Tools Command Prompt。

## 验证与测试

测试分为：
1. 单元/静态检查。
2. 合成资料的集成与 E2E 测试。
3. 真实模型推理、性能和资源测试。
4. 经授权且人工校对的真实课堂端到端验收。

每次发布在 GitHub Release 中记录构建提交、安装包校验值和实测范围。详见 [基准测试计划](docs/testing/benchmark.md)。

## 文档索引

- [AGENTS.md](AGENTS.md)：Agent 开发约定和安全边界。
- [V1.0 验收标准](docs/product/acceptance.md)：功能范围、验收门槛和发布条件。
- [架构总览](docs/architecture/overview.md)：组件职责、数据流和任务执行。
- [数据契约](docs/architecture/data-contracts.md)：数据对象、证据关系和版本兼容原则。
- [模型基准测试计划](docs/testing/benchmark.md)：WER、DER、RTF、显存和真实课堂评估。
- [云端 Provider 与隐私](docs/product/cloud-providers.md)：授权、最小化发送、密钥与 Provider 适配。
- [开发工作流](docs/development/workflow.md)：分支、PR、测试和 Agent 协作。
- [架构决策记录索引](docs/decisions/README.md)：关键决策及其原因。

## 许可证

许可证文件以仓库根目录 `LICENSE` 为准。若仓库尚未提供 LICENSE，不应仅凭 README 推断项目已采用某种开源许可证。
