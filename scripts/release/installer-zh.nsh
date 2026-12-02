; ===========================================================================
;  AI Classroom 安装器语言文件（简体中文）
;
;  Tauri 生成的模板固定插入 `!insertmacro MUI_LANGUAGE "English"` 再 include
;  它自己写出的 English.nsh。build-unified.py 把这两处换成 SimpChinese + 本文
;  件，装出来的向导才是中文的；否则「下一步 / 取消 / 正在安装」全是英文。
;
;  LangString 的 id 必须与模板里 $(...) 引用的一一对应：漏一个，运行时就会把
;  id 名字直接打到界面上。tests/release/test_build_unified.py 会比对这份清单
;  与 Tauri 生成文件里的 id 集合。
; ===========================================================================

LangString addOrReinstall ${LANG_SIMPCHINESE} "添加/重新安装组件"
LangString alreadyInstalled ${LANG_SIMPCHINESE} "已安装"
LangString alreadyInstalledLong ${LANG_SIMPCHINESE} "已安装 ${PRODUCTNAME} ${VERSION}。请选择要执行的操作，然后点击下一步。"
LangString appRunning ${LANG_SIMPCHINESE} "${PRODUCTNAME} 正在运行。请先关闭它，然后重试。"
LangString noPermissionToCloseApp ${LANG_SIMPCHINESE} "没有权限关闭 ${PRODUCTNAME}，请手动关闭后重试。"
LangString appRunningOkKill ${LANG_SIMPCHINESE} "${PRODUCTNAME} 正在运行。$\n点击确定结束它。"
LangString chooseMaintenanceOption ${LANG_SIMPCHINESE} "选择要执行的操作。"
LangString chooseHowToInstall ${LANG_SIMPCHINESE} "选择 ${PRODUCTNAME} 的安装方式。"
LangString createDesktop ${LANG_SIMPCHINESE} "创建桌面快捷方式"
LangString dontUninstall ${LANG_SIMPCHINESE} "不卸载旧版本"
LangString dontUninstallDowngrade ${LANG_SIMPCHINESE} "不卸载旧版本（本安装程序禁止不卸载直接降级）"
LangString failedToKillApp ${LANG_SIMPCHINESE} "无法结束 ${PRODUCTNAME}。请先关闭它，然后重试。"
LangString installingWebview2 ${LANG_SIMPCHINESE} "正在安装 WebView2 运行时…"
LangString newerVersionInstalled ${LANG_SIMPCHINESE} "本机已安装更新版本的 ${PRODUCTNAME}。不建议安装旧版本；如确需回退，请先卸载当前版本。"
LangString older ${LANG_SIMPCHINESE} "更旧"
LangString olderOrUnknownVersionInstalled ${LANG_SIMPCHINESE} "本机安装的是 $R4 版本的 ${PRODUCTNAME}。建议先卸载当前版本再安装。"
LangString silentDowngrades ${LANG_SIMPCHINESE} "本安装程序禁止降级，无法继续静默安装；请改用图形界面安装程序。$\n"
LangString unableToUninstall ${LANG_SIMPCHINESE} "无法卸载！"
LangString uninstallApp ${LANG_SIMPCHINESE} "卸载 ${PRODUCTNAME}"
LangString uninstallBeforeInstalling ${LANG_SIMPCHINESE} "安装前先卸载"
LangString unknown ${LANG_SIMPCHINESE} "未知"
LangString webview2AbortError ${LANG_SIMPCHINESE} "WebView2 安装失败。缺少它应用无法启动，请重启安装程序后重试。"
LangString webview2DownloadError ${LANG_SIMPCHINESE} "错误：WebView2 下载失败 - $0"
LangString webview2DownloadSuccess ${LANG_SIMPCHINESE} "WebView2 引导程序下载完成"
LangString webview2Downloading ${LANG_SIMPCHINESE} "正在下载 WebView2 引导程序…"
LangString webview2InstallError ${LANG_SIMPCHINESE} "错误：WebView2 安装失败，退出码 $1"
LangString webview2InstallSuccess ${LANG_SIMPCHINESE} "WebView2 安装完成"
LangString deleteAppData ${LANG_SIMPCHINESE} "同时删除课堂数据（数据库、录音、笔记，无法恢复）"
