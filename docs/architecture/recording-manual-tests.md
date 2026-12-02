# 原生录音：真机测试清单

这份清单列的是**自动化测试覆盖不到**的内容。自动化部分见 §1。

跑真机前先确认：没有别的 `classroom-companion` 进程在跑（`single_instance` 会让第二个实例
直接退出），库根为空或已备份。

标记含义：

- **PASS** — 本轮实际执行过，有结果
- **FAIL** — 执行过，有问题
- **MANUAL REQUIRED** — 需要硬件或人工判断，本轮未执行
- **BLOCKED** — 环境不允许

---

## 1. 自动化覆盖（不需要人）

```powershell
# 单元 + 集成（含录音模块全部非硬件测试）
cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml --bins --tests

# 需要真实麦克风，默认跳过
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --bin classroom-companion `
  -- --ignored device_tests --nocapture

# 90 分钟长跑（默认跳过；RECORDING_MINUTES=5 可缩短）
cargo test --release --manifest-path apps/desktop/src-tauri/Cargo.toml --bin classroom-companion `
  -- --ignored long_run --nocapture
```

| 覆盖项 | 测试名 |
|---|---|
| 真实录音产出可播放 WAV | `a_real_recording_becomes_a_playable_wav` |
| 录音里有真实音频（非静音） | `the_recording_contains_actual_audio` |
| 长录有界且无损 | `a_long_recording_stays_bounded_and_lossless` |
| 指定不存在的设备被拒绝、不回落 | `a_named_device_that_does_not_exist_is_refused_not_substituted` |
| 不指定设备时用系统默认并报出名字 | `no_device_means_the_system_default_and_says_so` |
| 崩溃后下次启动能报出来 | `an_interrupted_recording_is_reported_on_next_start` |
| 导入建课堂 + 素材 + 硬链接 | `an_imported_recording_becomes_a_lesson_with_an_asset` |
| 导入失败保留源文件 | `a_failed_import_keeps_the_recording_on_disk` |
| 重复恢复不产生重复课堂 | `preparing_twice_is_harmless` |
| 检查点更新清单 | `a_checkpoint_records_the_frame_count_in_the_manifest` |
| 迟到检查点不覆盖已完成状态 | `a_late_checkpoint_does_not_reopen_a_finished_recording` |
| 收尾文件名不带双扩展名 | `publishing_strips_the_partial_suffix_completely` |
| 波形窗口/排序/容量 | `level::*`（6 条） |
| 波形事件不发重复 | `monitor::*`（2 条） |

---

## 2. 设备

### 2.1 内置麦克风

| 步骤 | 期望 | 结果 |
|---|---|---|
| 打开录音页 | 「麦克风」块显示系统默认设备名 | PASS |
| 开始录音 | 计时开始，波形出现 | PASS |
| 播放音乐/说话 | 波形随之起伏，静音段塌回中心线 | PASS（用扬声器播 mp3 拾音） |
| 停止 | 结果卡显示时长/大小/格式/完整性 | PASS |

### 2.2 USB 麦克风

| 步骤 | 期望 | 结果 |
|---|---|---|
| 插上 USB 麦克风 | 「更多设置」→ 麦克风列表里出现 | MANUAL REQUIRED |
| 选它并录音 | 设备名显示为 USB 麦 | MANUAL REQUIRED |
| 录音中拔掉 | **停止并报"录音过程中麦克风断开"**，文件保留 | MANUAL REQUIRED（只有代码审查） |
| 重新插上后再次录音 | 能正常开始 | MANUAL REQUIRED |

> 「录音中拔掉」这条对应 `EndReason::RecorderFailed` → `StopKind::DeviceLost`。
> 代码路径确认存在并有单元测试覆盖 `warning` 生成，但**没有在真实硬件上执行过**。
> 任务书 §13 把它列为稳定性验收项，这里如实标为未验证。

### 2.3 设备不存在

| 步骤 | 期望 | 结果 |
|---|---|---|
| 用一个已拔掉的设备 ID 开始录音 | 报错，且暂存目录不留任何文件 | PASS（自动化） |

### 2.4 权限被拒绝

| 步骤 | 期望 | 结果 |
|---|---|---|
| Windows 设置里关掉麦克风权限 | 界面显示明确提示，「开始录音」禁用 | MANUAL REQUIRED |

---

## 3. 时长

| 时长 | 期望 | 结果 |
|---|---|---|
| 10 秒 | 正常收尾 | PASS |
| 1 分钟 | 正常收尾，波形滚动流畅 | PASS |
| 5 分钟 | 无溢出 | PASS（`RECORDING_MINUTES=5` 预演） |
| **90 分钟** | 无溢出，内存零增长 | **PASS**（5400.2 秒 / 989 MB / `complete=true` / 溢出 0 次 / 工作集 14.8 MB 全程不变） |

---

## 4. 异常

### 4.1 程序强制结束

| 步骤 | 期望 | 结果 |
|---|---|---|
| 录音中在任务管理器结束进程 | 下次启动出现「有 1 段录音没有收尾」 | PASS |
| 展开并「恢复并保存」 | 时长按文件实际内容算，能导入成课堂 | PASS（本轮在界面上走通） |
| 「删除录音」 | 文件与清单一起删掉，提示条消失 | PASS |
| 「取消」 | 什么都不变 | PASS |

### 4.2 录音中关窗口

| 步骤 | 期望 | 结果 |
|---|---|---|
| 录音中点窗口关闭 | 出现「正在录音，先停一下」+ 已录时长 | PASS |
| 「继续录音」 | 提示消失，录音继续 | PASS |
| 「停止录音并退出」 | 先收尾再退出；文件落在暂存目录，`status=validating`，文件名 `{id}.wav` | PASS |
| 提示出现后再点一次关闭 | 强制退出，`.partial` 保留 | MANUAL REQUIRED |

### 4.3 断电

| 步骤 | 期望 | 结果 |
|---|---|---|
| 录音中强制断电 | 重启后能报出未收尾录音，救回最后一次 flush 之前的部分 | MANUAL REQUIRED（只验证了"flush 之后文件可读"） |

### 4.4 缓冲溢出

| 步骤 | 期望 | 结果 |
|---|---|---|
| 人为制造写盘拥塞 | 波形区显示「缓冲溢出，这段录音不完整」，停止后 `complete=false` | MANUAL REQUIRED（单元测试覆盖计数与判定） |

### 4.5 磁盘写保护

| 步骤 | 期望 | 结果 |
|---|---|---|
| 把库根设为只读后开始录音 | 立即报错，不进入录音状态 | MANUAL REQUIRED |

---

## 5. 导入与后续

| 步骤 | 期望 | 结果 |
|---|---|---|
| 录完点「创建课堂」 | 新课堂出现在列表，素材是 wav，能播放 | PASS |
| 暂存目录 | 导入后文件与清单都被清掉 | PASS |
| 课堂里加 PPT/PDF | 正常 | PASS（既有功能） |
| 启动 AI 处理 | 走既有 Job Scheduler 与 Worker | PASS（既有功能，录音素材与导入的 mp3 同路径） |
| 删除刚建的课堂 | 正常 | PASS |

---

## 6. 视口与刷新

| 场景 | 期望 | 结果 |
|---|---|---|
| 窗口拉宽/拉窄 | 波形重绘填满，不拉伸模糊 | PASS |
| 录音中切到别的页面再回来 | 波形继续，不重置 | PASS |
| 录音中窗口最小化再恢复 | 波形继续，计时不跳 | PASS |
| 高 DPI（150%） | 波形清晰，不模糊 | MANUAL REQUIRED |

---

## 7. 回归

| 项目 | 结果 |
|---|---|
| 导入 mp3/m4a 建课堂 | PASS（既有 5 节课未受影响） |
| 课堂播放 | PASS |
| 备份与恢复 | PASS |
| 声音搜索 | PASS |
