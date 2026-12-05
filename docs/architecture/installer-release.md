# Windows 安装包：构建、签名与发布

面向执行，不解释设计动机。审计结论与已知缺陷见
[安装与部署系统：现状审计与实施记录](../reports/installer-audit-2.3.md)。

## 1. 一条命令构建

```powershell
pwsh -NoProfile -File scripts/release/build-windows.ps1
```

产物：

```
apps/desktop/src-tauri/target/release/distribution/AI-Classroom-Setup-x64.exe
apps/desktop/src-tauri/target/release/distribution/AI-Classroom-Setup-x64.exe.sha256
```

脚本内部顺序：`npm run tauri build -- --bundles nsis`（生成模板）→ `build-unified.py`
（注入界面/语言/图标 + 校验）→ `sign-installer.ps1`（有证书才签）→ 写哈希文件。

`build-windows.ps1 -SkipFrontendBuild` 只对已有前端产物有用；正常构建不要用它。

## 2. 只重新生成安装包（前端与 Rust 都已构建过）

```powershell
python -B scripts/release/build-unified.py `
  --template apps/desktop/src-tauri/target/release/nsis/x64/installer.nsi `
  --makensis "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe" `
  --output apps/desktop/src-tauri/target/release/distribution/AI-Classroom-Setup-x64.exe
```

输出文件必须**不存在**，否则脚本拒绝覆盖——先删旧文件。

## 3. 签名

没有证书时这一步输出 `unsigned`，不做自签。

```powershell
$env:CLASSROOM_SIGN_PFX      = (Resolve-Path -LiteralPath '<签名证书路径>').Path
$env:CLASSROOM_SIGN_PASSWORD = '<password>'
pwsh -NoProfile -File scripts/release/build-windows.ps1
```

或用证书存储里的指纹：`CLASSROOM_SIGN_THUMBPRINT`。

CI 用仓库 secrets：`CLASSROOM_SIGN_PFX`（base64 或路径）、`CLASSROOM_SIGN_PASSWORD`。
未配置时流水线照常跑，只是产物未签名。

## 4. 验证

```powershell
# 模板回归（锚点、页面顺序、语言 id 覆盖）
python -m unittest discover -s tests/release -v

# 安装 → 升级 → 降级拒绝 → 占用拒绝 → 卸载 → 数据保全
pwsh -NoProfile -File scripts/release/installer-smoke.ps1 `
  -Setup apps/desktop/src-tauri/target/release/distribution/AI-Classroom-Setup-x64.exe
```

`installer-smoke.ps1` 会先导出 `HKCU` 的卸载登记项与快捷方式，跑完在 `finally` 里恢复；
它会删除并重建这两个注册表键，**不要在有未提交手工改动的机器上并行跑别的安装任务**。

发版前的一键门禁（含构建、两个 crate 的测试、前端、E2E、槽位、安装包）：

```powershell
pwsh -NoProfile -File scripts/release/verify-release.ps1
```

## 5. 发布

```bash
git tag v2.3.0 && git push origin v2.3.0
```

CI 在 tag 上会构建、测试、装一遍再卸一遍，然后把 `AI-Classroom-Setup-x64.exe` 与
`.sha256` 挂到 Release。安装包不含模型权重与 AI 运行时（约 14.5 GB），首次启动后由
应用内下载。

## 6. 本机安装/卸载（手动验收用）

```powershell
# 静默安装到指定目录（中文与空格都验证过）
$installDir = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'AI Classroom Companion'
Start-Process -FilePath '.\AI-Classroom-Setup-x64.exe' -ArgumentList ("/S /D=" + $installDir) -Wait

# 卸载（保留用户数据）
& (Join-Path $installDir 'uninstall.exe') /S
```

退出码：0 成功；23 程序/Worker/更新器占用；24 无法确认占用状态；25 注册表有记录但
程序文件缺失；26 拒绝降级；27 系统版本过低；28 内部更新器正在切槽。

## 7. 人工验收清单（自动化覆盖不到的部分）

每条都要在**干净 Windows 11 虚拟机**上做，不能在本机代跑。

| # | 项目 | 期望 | 状态 |
|---|---|---|---|
| 1 | 干净系统双击安装包，四页向导走完 | 中文界面，进度真实，完成页可勾选立即启动 | 未测 |
| 2 | 安装路径含中文与空格 | 正常安装、正常启动 | 未测（自动化已覆盖静默路径） |
| 3 | 安装到非系统盘 | 正常 | 未测（自动化已覆盖静默路径） |
| 4 | 缺少 WebView2 的机器 | 自动下载引导程序；离线则给出中文失败原因 | 未测 |
| 5 | 应用运行时双击安装包 | 弹框要求先退出，安装不继续 | 未测（自动化覆盖了文件占用路径） |
| 6 | Worker 正在转录音频时安装 | 同上 | 未测 |
| 7 | 安装后立即启动 | 应用打开，顶部显示「AI 运行环境还没装完」并给出体积 | 未测 |
| 8 | 无模型时录音 / 导入 / 看已有课堂 | 都能正常工作，不报错退出 | 未测 |
| 9 | 已装 2.3.0 时再运行安装包 | 显示「升级」，路径只读，装完数据不变 | 未测（结构已实现） |
| 10 | 用旧版本安装包覆盖新版本 | 被拒绝，退出码 26 | 未测（自动化用伪造版本号覆盖过） |
| 11 | 卸载 | 程序、快捷方式、卸载项消失；数据库与录音仍在 | 未测（自动化已覆盖） |
| 12 | 卸载时勾选「同时删除课堂数据」 | 明确二次确认后才删除 | 未测 |
| 13 | 安装过程中强制断电后重装 | 能重新安装成功，不留半装状态 | 未测 |
