; ===========================================================================
;  AI Classroom —— 安装向导界面与安装前预检
;
;  由 build-unified.py 注入 Tauri 生成的 installer.nsi（注入点：紧跟 InstallDir
;  之后，此时 PRODUCTNAME / VERSION / UNINSTKEY 等 define 都已存在，Function
;  体里的 ${...} 才能在解析期展开）。
;
;  这里只做三件事：
;    1. 四个向导页面的界面与输入校验；
;    2. 安装前的环境 / 进程 / 更新器互斥检查；
;    3. 快捷方式的按选项创建。
;  复制哪些文件仍由 Tauri 模板决定，本文���不碰文件清单。
;
;  寄存器约定（页面函数内）：$0 $$1 $2 放控件句柄，$R0 放页面句柄。
;  .onInit 内：$R6~$R9 由各自的宏独占，互不串用。
; ===========================================================================

!include "LogicLib.nsh"
!include "WinVer.nsh"

; 深蓝 #0F6CBD。SetCtlColors 收的是 0xRRGGBB（不是文档里常写的 BBGGRR）：
; 按 BBGGRR 写会得到橙色，实测确认。
!define CLASSROOM_ACCENT 0x0F6CBD
; 中文字面用微软雅黑 UI：Win8 起系统自带，比 Segoe UI 链接到雅黑时的字重与字宽稳定。
!define CLASSROOM_FACE "Microsoft YaHei UI"
!define CLASSROOM_TEXT 0x1F2937
!define CLASSROOM_MUTED 0x5B6675
!define CLASSROOM_LINE 0xE0E0E0

Var ClassroomDpi
Var ClassroomFontBrand
Var ClassroomFontLead
Var ClassroomFontBody
Var ClassroomFontSmall
Var ClassroomPathField
Var ClassroomDesktopBox
Var ClassroomStartMenuBox
Var ClassroomRunBox
Var ClassroomDesktop
Var ClassroomStartMenu
Var ClassroomRun
Var ClassroomUpgrade
Var ClassroomInstalledVersion

; ---------------------------------------------------------------------------
;  字体：按 DPI 换算点数，全用 Segoe UI（GDI 会自动链接到微软雅黑显示中文）
; ---------------------------------------------------------------------------
!macro ClassroomFont points weight out
  IntOp $5 ${points} * $ClassroomDpi
  IntOp $5 $5 / 72
  IntOp $5 $5 * -1
  System::Call 'gdi32::CreateFontW(i r5, i 0, i 0, i 0, i ${weight}, i 0, i 0, i 0, i 1, i 0, i 0, i 5, i 0, w "${CLASSROOM_FACE}") p.r6'
  StrCpy ${out} $6
!macroend

!macro ClassroomFontFree handle
  ${If} ${handle} != 0
    System::Call 'gdi32::DeleteObject(p ${handle})'
  ${EndIf}
!macroend

!macro ClassroomApplyFont control font
  SendMessage ${control} ${WM_SETFONT} ${font} 1
!macroend

Function ClassroomPrepareFontsOnce
  ${If} $ClassroomFontBody != 0
    Return
  ${EndIf}
  StrCpy $ClassroomDpi 96
  FindWindow $0 "#32770" "" $HWNDPARENT
  ${If} $0 != 0
    System::Call 'user32::GetDpiForWindow(p r0) i .r1'
    ${If} $1 > 0
      StrCpy $ClassroomDpi $1
    ${EndIf}
  ${EndIf}
  !insertmacro ClassroomFont 20 700 $ClassroomFontBrand
  !insertmacro ClassroomFont 13 600 $ClassroomFontLead
  !insertmacro ClassroomFont 11 400 $ClassroomFontBody
  !insertmacro ClassroomFont 10 400 $ClassroomFontSmall
FunctionEnd


; 顶部那条 2u 高的强调色细线：一个没有文字的 STATIC，靠背景色画出来。

; ---------------------------------------------------------------------------
;  整块可滚动的正文：一个 RichEdit 里装下标题、副标题、版本与正文，
;  再用字符格式分出层级。NSIS 的页是固定尺寸的，只有 RichEdit 能滚动，
;  所以"一整块"和"字体分级"只能落在同一个控件里。
;
;  CHARFORMATW 布局（32 位）：
;    0  cbSize(4) 4  dwMask(4) 8  dwEffects(4) 12 yHeight(twips)
;    16 yOffset(4) 20 crTextColor(4) 24 bCharSet(1) 25 bPitchAndFamily(1)
;    26 szFaceName[32]
!macro ClassroomFormatRich rich begin end points bold
  System::Alloc 92
  Pop $9
  IntOp $8 ${points} * 20
  ; 只改字号与粗体：CFM_SIZE|CFM_COLOR|CFM_BOLD = 0xC0000001。
  System::Call '*$9(i 92, i 0xC0000001, i ${bold}, i r8, i 0, i 0)'
  SendMessage ${rich} 0x00B1 ${begin} ${end}       ; EM_SETSEL
  SendMessage ${rich} 0x0444 1 $9                  ; EM_SETCHARFORMAT(SCF_SELECTION)
  System::Free $9
!macroend

!macro ClassroomAccentBar out
  ${NSD_CreateLabel} 0 0 100% 2u ""
  Pop ${out}
  SetCtlColors ${out} ${CLASSROOM_ACCENT} ${CLASSROOM_ACCENT}
!macroend

; ---------------------------------------------------------------------------
;  安装前检查失败时的统一出口。
;
;  静默安装（/S）与被动安装（/P）没有人会去点「确定」：在那里弹 MessageBox
;  等于把安装器挂死——实测 /S + 降级会卡满 180 秒超时。静默/被动路径必须只写
;  退出码，让调用方（CI、更新器、脚本）看见失败原因。
; ---------------------------------------------------------------------------
!macro ClassroomAbort code message
  !define ClassroomAbortId ${__LINE__}
  IfSilent classroom_quiet_${ClassroomAbortId}
  StrCmp $PassiveMode 1 classroom_quiet_${ClassroomAbortId}
    MessageBox MB_ICONSTOP|MB_OK "${message}"
  classroom_quiet_${ClassroomAbortId}:
  SetErrorLevel ${code}
  Abort
  !undef ClassroomAbortId
!macroend

; ---------------------------------------------------------------------------
;  进程占用检查（Restart Manager）
;
;  Tauri 模板只检查 $INSTDIR 下的主程序。两个它看不见的持有者会让升级中途失败：
;    · $INSTDIR\runtime\python.exe —— Worker 子进程；
;    · $INSTDIR\updater\candidate-*\payload\classroom-companion.exe —— 内部更新器
;      切槽后实际在跑的那份程序（不是 $INSTDIR 里的入口）。
;  RmRegisterResources 支持一次注册多个路径，所以一次会话全部登记、一次查询。
; ---------------------------------------------------------------------------
!macro ClassroomRequireClosed path
  !define ClassroomGuardId ${__LINE__}
  StrCpy $R6 0
  IfFileExists "${path}" 0 guard_main_missing_${ClassroomGuardId}
    StrCpy $R6 1
  guard_main_missing_${ClassroomGuardId}:
  IfFileExists "$INSTDIR\runtime\python.exe" 0 guard_worker_missing_${ClassroomGuardId}
    StrCpy $R6 1
  guard_worker_missing_${ClassroomGuardId}:
  StrCmp $R6 1 0 guard_done_${ClassroomGuardId}

  !insertmacro RestartManager_StartSession $R7
  StrCmp $R7 "" guard_check_failed_${ClassroomGuardId}
  StrCpy $R6 0

  IfFileExists "${path}" 0 guard_skip_main_${ClassroomGuardId}
    !insertmacro RestartManager_RegisterFile $R7 "${path}"
    StrCmp $0 0 0 guard_skip_main_${ClassroomGuardId}
    IntOp $R6 $R6 + 1
  guard_skip_main_${ClassroomGuardId}:

  IfFileExists "$INSTDIR\runtime\python.exe" 0 guard_skip_worker_${ClassroomGuardId}
    !insertmacro RestartManager_RegisterFile $R7 "$INSTDIR\runtime\python.exe"
    StrCmp $0 0 0 guard_skip_worker_${ClassroomGuardId}
    IntOp $R6 $R6 + 1
  guard_skip_worker_${ClassroomGuardId}:

  FindFirst $R5 $R8 "$INSTDIR\updater\candidate-*"
  guard_slot_loop_${ClassroomGuardId}:
    StrCmp $R8 "" guard_slot_done_${ClassroomGuardId}
    IfFileExists "$INSTDIR\updater\$R8\payload\${MAINBINARYNAME}.exe" 0 guard_slot_next_${ClassroomGuardId}
      !insertmacro RestartManager_RegisterFile $R7 "$INSTDIR\updater\$R8\payload\${MAINBINARYNAME}.exe"
      StrCmp $0 0 0 guard_slot_next_${ClassroomGuardId}
      IntOp $R6 $R6 + 1
    guard_slot_next_${ClassroomGuardId}:
    FindNext $R5 $R8
    Goto guard_slot_loop_${ClassroomGuardId}
  guard_slot_done_${ClassroomGuardId}:
  FindClose $R5

  StrCmp $R6 0 guard_nothing_registered_${ClassroomGuardId}
  System::Call 'RSTRTMGR::RmGetList(p R7, *i .r1, *i .r2, p 0, *i .r3) i .r4'
  !insertmacro RestartManager_EndSession $R7
  StrCmp $4 "0" guard_done_${ClassroomGuardId}
  StrCmp $4 "234" 0 guard_check_failed_${ClassroomGuardId}
  !insertmacro ClassroomAbort 23 "请先结束正在处理的课堂任务并退出 AI Classroom，再继续安装。$\r$\n$\r$\n若任务队列里还有未完成的课堂，退出后任务会在下次启动时继续。"

  guard_nothing_registered_${ClassroomGuardId}:
  !insertmacro RestartManager_EndSession $R7
  Goto guard_done_${ClassroomGuardId}

  guard_check_failed_${ClassroomGuardId}:
  !insertmacro ClassroomAbort 24 "无法确认当前程序是否已关闭。$\r$\n$\r$\n请在任务管理器中结束 classroom-companion.exe 与 runtime\python.exe 后重试；若仍然失败，请重启 Windows 再安装。"

  guard_done_${ClassroomGuardId}:
  !undef ClassroomGuardId
!macroend

; ---------------------------------------------------------------------------
;  内部更新器互斥：安装器与 updater 都在改程序文件时必须只留一个。
;  update.lock 存在且被独占打开过，说明更新器正在切槽。
; ---------------------------------------------------------------------------
!macro ClassroomCheckUpdaterLock
  !define ClassroomLockId ${__LINE__}
  IfFileExists "$INSTDIR\updater\update.lock" 0 lock_free_${ClassroomLockId}
    ; share=0：拿得到句柄说明没人持有，拿不到说明更新器正在写。
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\updater\update.lock", i 0x80000000, i 0, p 0, i 3, i 0x00000080, p 0) p .r0'
    StrCmp $0 -1 lock_busy_${ClassroomLockId}
    System::Call 'kernel32::CloseHandle(p r0)'
    Goto lock_free_${ClassroomLockId}
  lock_busy_${ClassroomLockId}:
    !insertmacro ClassroomAbort 28 "程序更新正在进行中。$\r$\n$\r$\n请等待更新完成后再安装；此时覆盖程序文件会让更新后的程序无法启动。"
  lock_free_${ClassroomLockId}:
  !undef ClassroomLockId
!macroend

; ---------------------------------------------------------------------------
;  安装前环境检查 + 选项默认值
; ---------------------------------------------------------------------------
!macro ClassroomCheckHost
  StrCpy $ClassroomDesktop 1
  StrCpy $ClassroomStartMenu 1
  StrCpy $ClassroomRun 1
  StrCpy $ClassroomUpgrade 0
  StrCpy $ClassroomInstalledVersion ""
  ; 模板里两个 CreateOrUpdate*Shortcut 都会读 $WixMode（迁移旧 WiX 安装时不清
  ; 快捷方式）。写它的人原本是已删除的维护选项页，这里补一个 0：本安装包从来
  ; 不是 WiX 装的，迁移分支永远不该走。
  StrCpy $WixMode 0

  ${IfNot} ${AtLeastWin10}
    !insertmacro ClassroomAbort 27 "AI Classroom 需要 Windows 10 或更高版本的 64 位系统。$\r$\n$\r$\n当前系统版本过低，安装已停止。"
  ${EndIf}
!macroend

; ---------------------------------------------------------------------------
;  已被安装过：原位升级 / 拒绝降级
;
;  Tauri 原版把 InstallLocation 读出来当目录用，但它自己写入时是带引号的
;  （InstallLocation = "$\"$INSTDIR$\""），于是 "C:\X\" 变成 C:\X"，后面的
;  FileExists 永远失败。这里两头都剥掉再判断。
; ---------------------------------------------------------------------------
!macro ClassroomDetectInstall
  ReadRegStr $R8 SHCTX "${UNINSTKEY}" "InstallLocation"
  ${If} $R8 == ""
    ReadRegStr $R8 SHCTX "${MANUPRODUCTKEY}" ""
    ${IfNot} ${FileExists} "$R8\${MAINBINARYNAME}.exe"
      StrCpy $R8 ""
    ${EndIf}
  ${EndIf}
  ${If} $R8 != ""
    StrCpy $R9 $R8 1
    ${If} $R9 == '"'
      StrCpy $R8 $R8 -1 1
    ${EndIf}
    StrLen $R9 $R8
    ${If} $R9 > 0
      IntOp $R9 $R9 - 1
      StrCpy $R9 $R8 1 $R9
      ${If} $R9 == '"'
        StrCpy $R8 $R8 -1
      ${EndIf}
    ${EndIf}
    StrLen $R9 $R8
    ${If} $R9 > 0
      IntOp $R9 $R9 - 1
      StrCpy $R9 $R8 1 $R9
      ${If} $R9 == "\"
        StrCpy $R8 $R8 -1
      ${EndIf}
    ${EndIf}

    ${IfNot} ${FileExists} "$R8\${MAINBINARYNAME}.exe"
      !insertmacro ClassroomAbort 25 "注册表里有上一版 AI Classroom 的安装记录，但程序文件已不在该目录：$\r$\n$R8$\r$\n$\r$\n请先删除这条安装记录，或用同一版本的安装包选择「修复」。"
    ${EndIf}

    StrCpy $INSTDIR $R8
    StrCpy $ClassroomUpgrade 1
    ReadRegStr $ClassroomInstalledVersion SHCTX "${UNINSTKEY}" "DisplayVersion"

    ${If} $ClassroomInstalledVersion != ""
      nsis_tauri_utils::SemverCompare "${VERSION}" $ClassroomInstalledVersion
      Pop $R9
      ${If} $R9 = -1
        !insertmacro ClassroomAbort 26 "本机已安装更新版本的 AI Classroom（$ClassroomInstalledVersion），本安装包是 ${VERSION}。$\r$\n$\r$\n降级会破坏已经升级过的课堂数据库，安装已停止。如需回退，请先卸载当前版本。"
      ${EndIf}
    ${EndIf}

    !insertmacro ClassroomRequireClosed "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $UpdateMode 1
  ${EndIf}
!macroend

; ---------------------------------------------------------------------------
;  快捷方式：$NoShortcutMode 是模板里两个 Create 函数的唯一开关，调用前设好即可
;  分别控制，不必改模板函数体（Tauri 重新生成模板时也不会撞车）。
; ---------------------------------------------------------------------------
!macro ClassroomCreateStartMenuShortcut
  ${If} $ClassroomStartMenu == 0
    StrCpy $NoShortcutMode 1
  ${Else}
    StrCpy $NoShortcutMode 0
  ${EndIf}
  Call CreateOrUpdateStartMenuShortcut
!macroend

!macro ClassroomCreateDesktopShortcut
  ${If} $ClassroomDesktop == 0
    StrCpy $NoShortcutMode 1
  ${Else}
    StrCpy $NoShortcutMode 0
  ${EndIf}
  Call CreateOrUpdateDesktopShortcut
!macroend

; ===========================================================================
;  Page 1 —— 欢迎
; ===========================================================================
Function ClassroomPageWelcome
  IfSilent classroom_welcome_skip
  StrCmp $PassiveMode 1 0 classroom_welcome_show
  classroom_welcome_skip:
    Abort
  classroom_welcome_show:

  Call ClassroomPrepareFontsOnce
  !insertmacro MUI_HEADER_TEXT "安装 AI Classroom" "版本与安装范围"

  nsDialogs::Create 1018
  Pop $R0
  ${If} $R0 == error
    Abort
  ${EndIf}

  !insertmacro ClassroomAccentBar $0

  ; 整块内容（标题也在一起）放进同一个可滚动区域：右侧一条滚动条控制全部文字。
  ; $3 放控件句柄，$R1..$R5 放各段文字，$R6..$R0 放字符区间。
  StrCpy $R1 "AI Classroom"
  StrCpy $R2 "课堂录音、逐字稿与备课助手"
  StrCpy $R3 "版本 ${VERSION}　·　当前用户安装，无需管理员权限"
  StrCpy $R4 "安装：主程序、前端、内置 Python 运行时与更新脚本。$\r$\n$\r$\nAI 运行时（约 5.5 GB）与模型（约 9 GB）不含在内，首次启动后按提示下载。$\r$\n$\r$\n课堂数据、录音、笔记与 API Key 不会被改动。"

  System::Call 'kernel32::LoadLibraryW(w "RichEd20.dll") i.r9'
  ${NSD_CreateRichEdit} 12u 6u -14u 128u ""
  Pop $3
  ${If} $3 == "error"
    ${NSD_CreateLabel} 12u 6u -14u 128u "AI Classroom$\r$\n课堂录音、逐字稿与备课助手$\r$\n版本 ${VERSION}　·　当前用户安装，无需管理员权限$\r$\n$\r$\n$R4"
    Pop $0
    !insertmacro ClassroomApplyFont $0 $ClassroomFontBody
    nsDialogs::Show
    Return
  ${EndIf}

  !insertmacro ClassroomApplyFont $3 $ClassroomFontBody   ; 控件默认是衬线体，必须先设
  ${NSD_SetText} $3 "$R1$\r$\n$R2$\r$\n$R3$\r$\n$\r$\n$R4"

  ; 四段文字的字符区间：[0,$R6) 标题，[$R7,$R8) 副标题，[$R9,$R0) 版本行，其余正文
  StrLen $R6 $R1
  IntOp $R7 $R6 + 2
  StrLen $R8 $R2
  IntOp $R8 $R8 + $R7
  IntOp $R9 $R8 + 2
  StrLen $R0 $R3
  IntOp $R0 $R0 + $R9
  StrCpy $R5 ""

  SendMessage $3 0x0448 0 0                       ; EM_SETTARGETDEVICE：按控件宽度换行
  !insertmacro ClassroomFormatRich $3 0 0 10 0    ; 全文先按正文大小
  !insertmacro ClassroomFormatRich $3 0 $R6 19 1  ; 标题 19pt 加粗
  !insertmacro ClassroomFormatRich $3 $R7 $R8 12 1 ; 副标题 12pt 加粗
  !insertmacro ClassroomFormatRich $3 $R9 $R0 10 0 ; 版本行 10pt
  SendMessage $3 0x0115 6 0                       ; WM_VSCROLL(SB_TOP)：回到顶部
  SendMessage $3 0x00B1 0 0                       ; EM_SETSEL(0,0)
  System::Call 'user32::GetWindowLongW(p r3, i -20) i.r1'
  IntOp $1 $1 & 0xFFFFFDFF                        ; 去掉 WS_EX_CLIENTEDGE：不要输入框边框
  System::Call 'user32::SetWindowLongW(p r3, i -20, i r1)'
  System::Call 'user32::SetWindowPos(p r3, p0, i0, i0, i0, i0, i 0x27)'
  System::Call 'user32::GetSysColor(i 15) i.r2'
  SendMessage $3 0x0443 0 $2                      ; 底色与对话框一致，整块不分家
  System::Call 'user32::ShowScrollBar(p r3, i 0, i 0)'  ; 只留纵向滚动条
  SendMessage $3 0x00CF 1 0                       ; 只读

  System::Call 'user32::RedrawWindow(p r0, p0, p0, i 0x0185)'
  nsDialogs::Show
FunctionEnd

; ===========================================================================
;  Page 2 —— 安装选项
; ===========================================================================
Function ClassroomPageOptions
  IfSilent classroom_options_skip
  StrCmp $PassiveMode 1 0 classroom_options_show
  classroom_options_skip:
    Abort
  classroom_options_show:

  Call ClassroomPrepareFontsOnce
  nsDialogs::Create 1018
  Pop $R0
  ${If} $R0 == error
    Abort
  ${EndIf}

  !insertmacro ClassroomAccentBar $0

  ; 这一页必须留出可交互控件（目录选择、两个勾选框），所以文字都放进两个
  ; RichEdit 块里：本页只要出现 RichEdit，同页的 Static 就不会被绘制（实测），
  ; 全部文字走 RichEdit 才不会有"某一行凭空消失"。
  ${If} $ClassroomUpgrade = 1
    !insertmacro MUI_HEADER_TEXT "升级 AI Classroom" "原位升级，保留已有数据"
    ${If} $ClassroomInstalledVersion == "${VERSION}"
      StrCpy $R1 "已安装 ${VERSION}，将重新安装"
    ${Else}
      StrCpy $R1 "已安装 $ClassroomInstalledVersion，将升级到 ${VERSION}"
    ${EndIf}
    StrCpy $R3 "$INSTDIR$\r$\n$\r$\n课堂数据保存在 $LOCALAPPDATA\${BUNDLEID}，与安装目录分开；装不装、升不升级都不动它。"
  ${Else}
    !insertmacro MUI_HEADER_TEXT "安装选项" "安装位置与快捷方式"
    StrCpy $R1 "选择安装位置"
    StrCpy $R3 "课堂数据保存在 $LOCALAPPDATA\${BUNDLEID}，与安装目录分开；装不装、升不升级都不动它。"
  ${EndIf}

  ; 磁盘空间检查：DriveSpace 默认返回「总容量/字节」，必须显式要 /D=F（可用）/S=M（MB）。
  ; 只在真的不够时提示——平时多一行字只会把这块撑出滚动条。
  StrCpy $R6 "$INSTDIR" 3
  ${If} $R6 != ""
    ${DriveSpace} "$R6" "/D=F /S=M" $1
    ${If} $1 != ""
    ${AndIf} $1 < 200
      StrCpy $R3 "$R3$\r$\n$\r$\n该磁盘只剩 $1 MB，装不下（约需 40 MB），请换一个位置。"
    ${EndIf}
  ${EndIf}


  ; 标题块
  System::Call 'kernel32::LoadLibraryW(w "RichEd20.dll") i.r9'
  ${NSD_CreateRichEdit} 12u 6u -14u 22u ""
  Pop $3
  ${If} $3 != "error"
    !insertmacro ClassroomApplyFont $3 $ClassroomFontBody
    ${NSD_SetText} $3 "$R1"
    StrLen $R6 $R1
    SendMessage $3 0x0448 0 0
    !insertmacro ClassroomFormatRich $3 0 $R6 14 1
    SendMessage $3 0x0115 6 0
    SendMessage $3 0x00B1 0 0
    System::Call 'user32::GetWindowLongW(p r3, i -20) i.r1'
    IntOp $1 $1 & 0xFFFFFDFF
    System::Call 'user32::SetWindowLongW(p r3, i -20, i r1)'
    System::Call 'user32::SetWindowPos(p r3, p0, i0, i0, i0, i0, i 0x27)'
    System::Call 'user32::GetSysColor(i 15) i.r2'
    SendMessage $3 0x0443 0 $2
    System::Call 'user32::ShowScrollBar(p r3, i 0, i 0)'
    SendMessage $3 0x00CF 1 0
  ${EndIf}

  ; 首次安装才有可改的路径；升级沿用原位置，路径放在下面的文字块里。
  ${If} $ClassroomUpgrade != 1
    ${NSD_CreateDirRequest} 12u 30u -27u 13u "$INSTDIR"
    Pop $ClassroomPathField
    !insertmacro ClassroomApplyFont $ClassroomPathField $ClassroomFontBody
  ${EndIf}

  ; 说明块
  ${If} $ClassroomUpgrade = 1
    StrCpy $R4 30
    StrCpy $R5 58
  ${Else}
    StrCpy $R4 46
    StrCpy $R5 40
  ${EndIf}
  ${NSD_CreateRichEdit} 12u $R4u -14u $R5u ""
  Pop $3
  ${If} $3 != "error"
    !insertmacro ClassroomApplyFont $3 $ClassroomFontBody
    ${NSD_SetText} $3 "$R3"
    SendMessage $3 0x0448 0 0
    SendMessage $3 0x0115 6 0
    SendMessage $3 0x00B1 0 0
    System::Call 'user32::GetWindowLongW(p r3, i -20) i.r1'
    IntOp $1 $1 & 0xFFFFFDFF
    System::Call 'user32::SetWindowLongW(p r3, i -20, i r1)'
    System::Call 'user32::SetWindowPos(p r3, p0, i0, i0, i0, i0, i 0x27)'
    System::Call 'user32::GetSysColor(i 15) i.r2'
    SendMessage $3 0x0443 0 $2
    System::Call 'user32::ShowScrollBar(p r3, i 0, i 0)'
    SendMessage $3 0x00CF 1 0
  ${EndIf}

  ${NSD_CreateCheckBox} 12u 92u -12u 12u "创建桌面快捷方式"
  Pop $ClassroomDesktopBox
  !insertmacro ClassroomApplyFont $ClassroomDesktopBox $ClassroomFontBody
  ${If} $ClassroomDesktop != 0
    ${NSD_Check} $ClassroomDesktopBox
  ${EndIf}

  ${NSD_CreateCheckBox} 12u 106u -12u 12u "创建开始菜单快捷方式"
  Pop $ClassroomStartMenuBox
  !insertmacro ClassroomApplyFont $ClassroomStartMenuBox $ClassroomFontBody
  ${If} $ClassroomStartMenu != 0
    ${NSD_Check} $ClassroomStartMenuBox
  ${EndIf}

  System::Call 'user32::RedrawWindow(p r0, p0, p0, i 0x0185)'
  nsDialogs::Show
FunctionEnd

Function ClassroomPageOptionsLeave
  ${NSD_GetState} $ClassroomDesktopBox $ClassroomDesktop
  ${NSD_GetState} $ClassroomStartMenuBox $ClassroomStartMenu

  ${If} $ClassroomUpgrade = 1
    Return
  ${EndIf}

  ${NSD_GetText} $ClassroomPathField $R1
  ${If} $R1 == ""
    MessageBox MB_ICONEXCLAMATION|MB_OK "请填写安装位置。"
    Abort
  ${EndIf}
  StrCpy $R2 $R1 2
  ${If} $R2 == "\\"
    MessageBox MB_ICONEXCLAMATION|MB_OK "不支持把 AI Classroom 安装到网络位置。请选择本机磁盘上的文件夹。"
    Abort
  ${EndIf}
  StrLen $R3 $R1
  ${If} $R3 < 4
    MessageBox MB_ICONEXCLAMATION|MB_OK "不能直接装到磁盘根目录，请在一级文件夹里，例如 D:\Apps\AI Classroom。"
    Abort
  ${EndIf}
  IntOp $R3 $R3 - 1
  StrCpy $R2 $R1 1 $R3
  ${If} $R2 == "\"
    StrCpy $R1 $R1 -1
  ${EndIf}

  ; 写一次试试：权限、非法字符、只读盘都会在这一步暴露，而不是装到一半失败。
  ClearErrors
  CreateDirectory "$R1"
  IfErrors 0 classroom_options_writable
    MessageBox MB_ICONEXCLAMATION|MB_OK "无法创建目录：$\r$\n$R1$\r$\n$\r$\n请换一个有写入权限的位置，或检查路径里是否含有非法字符。"
    Abort
  classroom_options_writable:

  StrCpy $INSTDIR $R1
FunctionEnd

; ===========================================================================
;  Page 4 —— 完成
; ===========================================================================
Function ClassroomPageFinish
  IfSilent classroom_finish_skip
  StrCmp $PassiveMode 1 0 classroom_finish_show
  classroom_finish_skip:
    Abort
  classroom_finish_show:

  Call ClassroomPrepareFontsOnce
  !insertmacro MUI_HEADER_TEXT "安装完成" "AI Classroom ${VERSION}"

  nsDialogs::Create 1018
  Pop $R0
  ${If} $R0 == error
    Abort
  ${EndIf}

  !insertmacro ClassroomAccentBar $0

  StrCpy $R1 "安装完成"
  StrCpy $R2 "AI Classroom ${VERSION} 已安装到"
  StrCpy $R3 "$INSTDIR"
  StrCpy $R4 "缺少 AI 运行时或模型时，首次启动会提示要下载的内容与体积，不会直接报错。$\r$\n$\r$\n课堂数据、录音与笔记都留在原处，安装与升级都不会碰。"

  System::Call 'kernel32::LoadLibraryW(w "RichEd20.dll") i.r9'
  ${NSD_CreateRichEdit} 12u 6u -14u 98u ""
  Pop $3
  ${If} $3 == "error"
    ${NSD_CreateLabel} 12u 6u -14u 98u "安装完成$\r$\n$\r$\nAI Classroom ${VERSION} 已安装到 $INSTDIR$\r$\n$\r$\n$R4"
    Pop $0
    !insertmacro ClassroomApplyFont $0 $ClassroomFontBody
    nsDialogs::Show
    Return
  ${EndIf}

  !insertmacro ClassroomApplyFont $3 $ClassroomFontBody
  ${NSD_SetText} $3 "$R1$\r$\n$R2$\r$\n$R3$\r$\n$\r$\n$R4"

  StrLen $R6 $R1
  IntOp $R7 $R6 + 2
  StrLen $R8 $R2
  IntOp $R8 $R8 + $R7
  IntOp $R9 $R8 + 2
  StrLen $R0 $R3
  IntOp $R0 $R0 + $R9

  SendMessage $3 0x0448 0 0
  !insertmacro ClassroomFormatRich $3 0 0 10 0
  !insertmacro ClassroomFormatRich $3 0 $R6 19 1
  SendMessage $3 0x0115 6 0
  SendMessage $3 0x00B1 0 0
  System::Call 'user32::GetWindowLongW(p r3, i -20) i.r1'
  IntOp $1 $1 & 0xFFFFFDFF
  System::Call 'user32::SetWindowLongW(p r3, i -20, i r1)'
  System::Call 'user32::SetWindowPos(p r3, p0, i0, i0, i0, i0, i 0x27)'
  System::Call 'user32::GetSysColor(i 15) i.r2'
  SendMessage $3 0x0443 0 $2
  System::Call 'user32::ShowScrollBar(p r3, i 0, i 0)'
  SendMessage $3 0x00CF 1 0

  ${NSD_CreateCheckBox} 12u 110u -12u 12u "立即启动 AI Classroom"
  Pop $ClassroomRunBox
  !insertmacro ClassroomApplyFont $ClassroomRunBox $ClassroomFontBody
  ${If} $ClassroomRun != 0
    ${NSD_Check} $ClassroomRunBox
  ${EndIf}

  GetDlgItem $0 $HWNDPARENT 1
  SendMessage $0 ${WM_SETTEXT} 0 "STR:完成"
  GetDlgItem $0 $HWNDPARENT 3
  ShowWindow $0 ${SW_HIDE}
  GetDlgItem $0 $HWNDPARENT 2
  ShowWindow $0 ${SW_HIDE}

  System::Call 'user32::RedrawWindow(p r0, p0, p0, i 0x0185)'
  nsDialogs::Show
FunctionEnd

Function ClassroomPageFinishLeave
  ${NSD_GetState} $ClassroomRunBox $ClassroomRun
  ${If} $ClassroomRun = 1
    Call RunMainBinary
  ${EndIf}
FunctionEnd

; ===========================================================================
;  Section 钩子
; ===========================================================================

; 安装前：把「已安装但程序文件缺失」这类问题挡在复制之前。
!macro NSIS_HOOK_PREINSTALL
  StrCmp $ClassroomUpgrade 1 0 classroom_preinstall_first
    DetailPrint "原位升级：保留 $INSTDIR 下的课堂数据与模型缓存"
    Goto classroom_preinstall_done
  classroom_preinstall_first:
    DetailPrint "首次安装：部署到 $INSTDIR"
  classroom_preinstall_done:
!macroend

; 卸载前：默认保留用户数据，只有用户显式勾选才删除，并且要说清删的是什么。
!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "保留课堂数据库、录音、笔记与模型缓存"
!macroend
