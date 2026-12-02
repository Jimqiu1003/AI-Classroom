# 安装与部署系统：现状审计与实施记录（2.3.0）

审计基于 `fix/reliability-2.2.x` 的实际代码与构建产物，不是设计意图。所有「验证过」
的结论后面都附了证据形式（命令、退出码、文件路径）；没有跑过的一律标「未测」。

---

## 1. 现状审计

### 1.1 构建流程

```
npm run tauri build -- --bundles nsis        (apps/desktop)
  ├─ beforeBuildCommand: npm run build && prepare-runtime.ps1
  ├─ cargo build --release                   → target/release/classroom-companion.exe
  └─ Tauri 生成 NSIS 模板                     → target/release/nsis/x64/installer.nsi
scripts/release/build-unified.py
  └─ 按锚点替换模板文本 → 临时 .nsi → makensis → setup.exe
```

关键事实：**Tauri 只负责生成模板，模板本身不是可发布的安装器**。发布用的界面、
语言、图标、安装前检查全部由 `build-unified.py` 注入。

### 1.2 Tauri 生成模板的定制点

原实现有 6 处替换（`unified-installer.nsh` 注入 + 5 处文本替换）。逐条核对后确认这些
锚点在 Tauri 2 的模板里稳定存在，问题不在方式而在**没有任何测试**：锚点漂移时
`replace_once` 会抛异常（好的部分），但页面级替换完全没有校验，删掉一个 `!insertmacro`
也能产出安装包。

### 1.3 安装路径与注册表

| 项 | 实际值 | 说明 |
|---|---|---|
| 安装模式 | `INSTALLMODE "currentUser"` | 不需要管理员权限 |
| 默认目录 | `$LOCALAPPDATA\AI Classroom Companion` | 来自模板，不是文档里写的 `%LOCALAPPDATA%\Programs\Jim\...` |
| 卸载登记 | `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\AI Classroom Companion` | |
| 厂商键 | `HKCU\Software\jim\AI Classroom Companion` | `MANUFACTURER = "jim"` |
| `InstallLocation` | `"$\"$INSTDIR$\""`（带引号） | **见 1.4 缺陷** |

任务书建议的默认路径与代码不符。按「不得擅自覆盖现有路径契约」的原则，**没有改默认
安装目录**：真实契约是 `$LOCALAPPDATA\${PRODUCTNAME}`，改了会让现有用户的升级路径
另起一个文件夹。文档与代码的不一致记录在此，代码为准。

### 1.4 已存在的真实缺陷

1. **升级时找不到原安装**。`ClassroomDetectInstall` 只剥掉 `InstallLocation` 的前引号，
   留下尾引号，`"C:\X"` 变成 `C:\X"`，随后的 `FileExists "$R8\classroom-companion.exe"`
   永远失败。表现是升级时提示「程序文件已不在该目录，请修复」。已在本机注册表上确认
   该值确实是带引号形式。
2. **静默安装会挂死**。所有拒绝路径都走 `MessageBox`；`/S` 下没有人点「确定」，安装器
   永久等待。实测 `/S` + 降级场景 180 秒超时。
3. **卸载默认文案会误导**。卸载确认页的勾选框文案是 `Delete the application data`，
   勾上会 `RmDir /r "$LOCALAPPDATA\local.jim.aiclassroom"` —— 那是课堂数据库所在目录。
   默认未勾选（已确认代码里没有 `BST_CHECKED`），但文案没说清删的是什么。
4. **进程检查只覆盖一个文件**。Restart Manager 只登记 `$INSTDIR\classroom-companion.exe`；
   Worker 子进程（`runtime\python.exe`）与内部更新器切槽后真正在跑的
   `updater\candidate-*\payload\classroom-companion.exe` 都看不见。
5. **与内部更新器无互斥**。更新器用 `updater\update.lock` 串行化，安装器完全不检查，
   两个写入者可以同时改程序文件。
6. **没有降级拦截的兜底**。`ALLOWDOWNGRADES` 被改成 `false`，但拦截逻辑在被删掉的
   维护选项页里；静默/被动路径下只有一段依赖 `!if` 的代码，交互式路径没有兜底。
7. **UI 是英文骨架**。Tauri 只生成 `English.nsh`，中文系统上看到的是「Next > / Cancel」。
8. **CI 不覆盖安装行为**。`.github/workflows/windows.yml` 只构建 + 跑单测/E2E，从未真正
   安装、升级、卸载过一次。

### 1.5 三层资源边界（核对结果）

| 层 | 位置 | 是否在安装包里 |
|---|---|---|
| 应用 | `$LOCALAPPDATA\AI Classroom Companion`（约 12.4 MiB） | 是 |
| 内置 Python 基础运行时 | 安装目录 `runtime\`（CPython 3.12.10 embed，约 11 MiB） | 是 |
| AI 运行时（torch / CUDA / worker 依赖） | 部署在应用外，约 5.5 GB | 否 |
| 模型库 | `storage.models.root` 可配，默认 `%LOCALAPPDATA%\local.jim.aiclassroom\models`；本机为 `D:\...\models` 14.5 GB | 否 |
| 课堂数据库 | `%LOCALAPPDATA%\local.jim.aiclassroom\classroom.db` | 否 |
| 课堂库（录音/课件/笔记） | 用户自选，本机 `C:\Users\Jim\Documents\录音` | 否 |

`prepare-runtime.ps1` 只解压 CPython embed 包（并校验 SHA-256），不会拉 torch，也不会
覆盖 AI 运行时——这一点与任务书担心的「误删基础运行时」相反：它是**唯一**提供基础
运行时的入口，安装器依赖它。

### 1.6 WebView2

`INSTALLWEBVIEW2MODE "downloadBootstrapper"`：仅当注册表查不到 WebView2 时才下载引导
程序，下载或安装失败 → `Abort` 并给出中文原因。离线机器装不上，这是已知边界。

### 1.7 更新系统与安装器的职责

| 功能 | 模块 | 本次是否改动 |
|---|---|---|
| 首次安装 / 修复 / 紧急重装 | NSIS | 重写界面与预检 |
| 常规更新 | 签名清单 + 候选暂存 + 槽位切换（`launch-classroom.ps1`） | 不动，只加互斥 |
| AI 运行时 | Runtime Manager | 不涉及 |
| 模型 | Model Manager | 不涉及 |
| 数据库迁移 | Rust Core（Schema 10） | 不涉及 |

---

## 2. 实施内容

### 2.1 安装向导（4 页，简体中文）

| 页 | 实现 | 内容 |
|---|---|---|
| 1 欢迎 | `Page custom ClassroomPageWelcome` | 品牌、版本、装什么/不装什么、数据在哪 |
| 2 安装选项 | `Page custom ClassroomPageOptions` | 路径（可改，升级时只读）、可用空间、桌面/开始菜单两个勾选 |
| 3 正在安装 | MUI 自带 `MUI_PAGE_INSTFILES` | 真实进度条与真实日志，失败保留完整原因 |
| 4 完成 | `Page custom ClassroomPageFinish` | 版本、安装位置、立即启动 |

删掉了 Tauri 的维护选项页（添加/卸载旧版本的二选一）——升级、修复、降级判断移到
`.onInit` 里自动完成，用户不需要理解「维护选项」。因此模板里 `PageReinstall` 相关
三个函数也被整块删除，否则链接器会报 6010（未引用函数）。

进度页刻意保留 MUI 实现：它给出的是真实字节进度与真实日志，换成自绘进度条就必须
自己接收 `Section` 内的进度回调，收益为零、引入虚假进度的风险很大。

### 2.2 安装前检查（全部走统一下发口）

`ClassroomAbort code message`：静默/被动模式下**只写退出码不弹窗**，交互模式才弹框。

| 代码 | 条件 |
|---|---|
| 23 | 程序 / Worker / 更新器槽位仍被占用 |
| 24 | Restart Manager 无法给出结论（失败即闭） |
| 25 | 注册表有安装记录但程序文件不在 |
| 26 | 已安装更新版本（拒绝降级） |
| 27 | 系统低于 Windows 10 |
| 28 | 内部更新器正在切槽（`update.lock` 被独占） |

进程检查一次登记三类路径：主程序、`runtime\python.exe`、`FindFirst` 枚举到的
`updater\candidate-*\payload\classroom-companion.exe`。

### 2.3 快捷方式

模板的 `CreateOrUpdateStartMenuShortcut` / `CreateOrUpdateDesktopShortcut` 只认全局
`$NoShortcutMode`。做法是**在调用前按勾选框设置该变量**，不改函数体——Tauri 升级模板
时不会冲突。升级模式（`UpdateMode=1`）下模板本身会跳过快捷方式重建，保留原有链接。

### 2.4 语言

Tauri 只生成英文包。新增 `scripts/release/installer-zh.nsh`，把模板引用的 27 个
`LangString` id 全部提供简体中文版本，并把 `!insertmacro MUI_LANGUAGE "English"` 换成
`"SimpChinese"`。`tests/release/test_build_unified.py` 会比对 id 集合，漏一个就失败
（漏掉的 id 会以名字形式直接显示在界面上）。

### 2.5 数据保护

- 安装只写 `$INSTDIR`，不碰数据目录、模型库、课堂库。
- 卸载默认保留全部用户数据；唯一会删数据的是卸载确认页的勾选框，文案改为
  「同时删除课堂数据（数据库、录音、笔记，无法恢复）」。
- `installer-smoke.ps1` 在安装、升级、卸载三个节点之后都比对数据库的大小与修改时间。

### 2.6 构建与签名

- `build-windows.ps1`：构建 → 注入 → 产出 `AI-Classroom-Setup-x64.exe` → 写同名
  `.sha256`（`sha256sum -c` 兼容格式）→ 尝试签名。
- `sign-installer.ps1`：有证书（`CLASSROOM_SIGN_PFX` + `CLASSROOM_SIGN_PASSWORD`，或
  `CLASSROOM_SIGN_THUMBPRINT`）才签，签完 `signtool verify /pa`；没有证书就明确输出
  `unsigned`。**本机与仓库都没有可用证书，本次产物未签名**，不做自签冒充。

### 2.7 CI

`windows.yml` 增加：模板回归测试 → 安装/升级/卸载回归 → 上传安装包与哈希；打 `v*` tag
时新建 Release 附上两个文件。

---

## 3. 验证结果

### 3.1 自动化

| 项目 | 结果 | 证据 |
|---|---|---|
| 安装器模板回归 | 18 通过 | `python -m unittest discover -s tests/release` |
| NSIS 编译 | 0 警告 0 错误 | `makensis /V2`，13 049 314 字节 |
| 安装/升级/降级/占用/卸载/数据保全 | 26 通过 0 失败 0 跳过，连续三次 | `installer-smoke.ps1` 输出 |
| 前端类型与构建 | 通过 | `tsc --noEmit`、`vite build` |

`installer-smoke.ps1` 实际验证到的东西（这是本机真机，不是模拟）：

- 干净状态下静默安装到 `D:\AI Classroom Install Test\课堂 中文 路径\AI Classroom Companion`
  （中文 + 空格 + 非系统盘），退出码 0，主程序 / `runtime\python.exe` / `worker.py` /
  `updater\launch-classroom.ps1` / `uninstall.exe` 全部就位，安装目录下没有 `models/`。
- 注册表 `DisplayVersion=2.3.0`、`InstallLocation` 与安装路径一致；开始菜单与桌面
  快捷方式都创建成功。
- 再次运行同一安装包：退出码 0，安装位置不变，程序文件被重写。
- `DisplayVersion` 伪造成 `99.0.0` 后安装：**退出码 26**（拒绝降级），程序文件未被覆盖。
- 独占打开主程序后安装：**退出码 23**（占用），程序仍在原处。
- 卸载：退出码 0，程序目录、注册表项、两个快捷方式全部删除。
- 课堂数据库在安装、升级、卸载之后大小与修改时间完全不变
  （`5029888:2026-12-01T10:33:39Z`）。

### 3.2 未测（不得当作通过）

| 项目 | 原因 |
|---|---|
| 干净 Windows 11 虚拟机首次安装 | 本机没有 Windows Sandbox（功能未启用，且当前会话无管理员权限开不出来） |
| 缺少 WebView2 的机器 | 同上，本机已装 WebView2 |
| 双击安装后的四页交互（页 3、页 4 截图） | 桌面输入在本轮被中断，只截到页 1 与页 2 |
| Worker 正在跑任务时安装 | 未启动真实 Worker 制造占用；只验证了主程序文件被占用的路径 |
| 真实断电 / 安装中途取消 | 未做 |
| 未签名安装包的 SmartScreen 提示 | 未在干净机器上观察 |

---

## 4. 风险与后续

1. **安装包未签名**。用户首次运行会看到 SmartScreen 警告。配好证书后
   `sign-installer.ps1` 会自动接管，CI 从 secrets 读。
2. **默认目录与任务书不一致**（`$LOCALAPPDATA\AI Classroom Companion` vs
   `%LOCALAPPDATA%\Programs\Jim\AI Classroom`）。保持现状是为了不打断已有用户的升级
   路径；要改就得同时写迁移逻辑，属于下一个版本的动作。
3. **`bundle/nsis` 里累积了 2.1.0/2.1.1/2.2.0 三个旧安装包**。发布脚本只认
   `distribution/AI-Classroom-Setup-x64.exe`，但目录里这些文件很容易被抓错。
4. **README 已经写着 v2.3.0 的 Release 链接**，而 tag 仍是 v2.2.0。发版前要么打 tag，
   要么改文案——不要让文档先于产物。
5. **`${NSD_CreateHLine}` 在中文页面里会盖住相邻控件**。实测加一条水平分割线会让它上面
   两个 label 不绘制。已移除该控件；以后加分割线要用 `SetCtlColors` 画细条，别再回到 HLine。

---

## 5. 界面实现的一个坑（写给以后维护的人）

NSIS 的向导页尺寸是固定的（300×140 对话框单位），**没有滚动条**。想「一整块内容可滚动 +
标题与正文分级」，只有一条路：把标题、副标题、版本、正文全部塞进同一个 RichEdit，
再用 `EM_SETCHARFORMAT` 分区间设置字号与粗体。

踩到的四个坑，都已在代码注释里标明原因：

1. `NSD_CreateLabel` 画的分割线（`${NSD_CreateHLine}`）会让它上面两行文字整个不绘制。
2. 同一页里只要出现 RichEdit，**普通 Static 文字就不再被绘制**——所以页面上所有文字
   必须走 RichEdit，不能一半 Static 一半 RichEdit。
3. RichEdit 默认是白底 + 下沉边框，像输入框。要去掉 `WS_EX_CLIENTEDGE` 并把
   `EM_SETBKGNDCOLOR` 设成 `COLOR_BTNFACE`，正文才和标题连成一块。
4. 字体句柄不能在「每页各建、离开即删」：前一页的控件还握着已删除的句柄，重绘时
   整行消失。改成进程内只建一次（`ClassroomPrepareFontsOnce`），退出时系统回收。

`CHARFORMATW` 的 `szFaceName` 偏移是 26，用 `System::Call` 顺序写结构体时容易错位两字节，
导致 GDI 回落到衬线体。最终只设 `CFM_SIZE | CFM_BOLD`（不改字体族），字体族由控件的
`WM_SETFONT` 统一给微软雅黑 UI。

## 6. 测试本身的一个缺陷（已修）

`installer-smoke.ps1` 最初在卸载后立刻断言注册表项与快捷方式已消失，会偶发失败：
NSIS 卸载程序会把自己复制到 `%TEMP%` 再运行，外层进程先返回。现在三条断言都改成
最多轮询 30 秒，连续三次 26/26 稳定通过。