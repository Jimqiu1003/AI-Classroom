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

当前处于项目初始化阶段。后续从 **Gate 0** 开始，在目标 Windows 电脑上用获准使用的课堂样本验证模型质量、运行耗时和显存占用，再确认模型配置并实现最小端到端流程。
