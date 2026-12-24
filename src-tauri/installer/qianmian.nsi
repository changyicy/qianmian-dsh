; NSIS installer for Qianmian DSH (Windows x64, per-user installation).
; Build from the project root after `cargo build --release` and `npm run build`:
;   makensis.exe src-tauri\installer\qianmian.nsi

Unicode True

!define APP_NAME "千面 DSH"
!define APP_VERSION "2.0.0"
!define APP_PUBLISHER "changyicy"
!define APP_EXE "qianmian-dsh.exe"
; makensis changes into this script's directory; the project root is two levels up.
!define PROJECT_ROOT "..\.."
!define OUT_DIR "${PROJECT_ROOT}\dist-installer"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\QianmianDSH"

Name "${APP_NAME} ${APP_VERSION}"
Caption "${APP_NAME} ${APP_VERSION} 安装程序"
OutFile "${OUT_DIR}\QianmianDSH_${APP_VERSION}_x64_setup.exe"
InstallDir "$LOCALAPPDATA\Programs\QianmianDSH"
InstallDirRegKey HKCU "Software\QianmianDSH" "InstallDir"
RequestExecutionLevel user
BrandingText "${APP_NAME} ${APP_VERSION}"
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "2.0.0.0"
VIAddVersionKey /LANG=2052 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=2052 "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey /LANG=2052 "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "Copyright © 2026 ${APP_PUBLISHER}. GPL-3.0-only."

!include "MUI2.nsh"

!define MUI_ICON "${PROJECT_ROOT}\src-tauri\icons\icon.ico"
!define MUI_UNICON "${PROJECT_ROOT}\src-tauri\icons\icon.ico"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "安装 ${APP_NAME} ${APP_VERSION}"
!define MUI_WELCOMEPAGE_TEXT "千面 DSH 是面向 Windows 的 DeepSeek Harness 多实例启动器。$\r$\n$\r$\n每个实例拥有独立的程序、配置、会话、插件与工作区。千面本身不包含 DeepSeek Harness；创建实例时，才会按所选官方版本从 DeepSeek 渠道获取并解包到该实例目录。$\r$\n$\r$\n点击「下一步」继续。"
!define MUI_DIRECTORYPAGE_TEXT_TOP "请选择千面 DSH 的安装位置。这是当前用户安装，不需要管理员权限，也不会改动已有实例或数据。"
!define MUI_FINISHPAGE_TITLE "${APP_NAME} 安装完成"
!define MUI_FINISHPAGE_TEXT "千面 DSH ${APP_VERSION} 已安装到你的电脑。$\r$\n$\r$\n可从开始菜单或桌面快捷方式启动。"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "运行 ${APP_NAME}"
!define MUI_FINISHPAGE_LINK "访问 DeepSeek Harness 官网"
!define MUI_FINISHPAGE_LINK_LOCATION "https://www.deepseek.com/harness/"
!define MUI_UNCONFIRMPAGE_TEXT_TOP "将从本机卸载千面 DSH。已创建的 DSH 实例、备份和下载缓存不会被删除。"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

Section "千面 DSH 主程序" SecMain
  SectionIn RO
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  SetOverwrite on

  File "${PROJECT_ROOT}\src-tauri\target\release\${APP_EXE}"
  File "/oname=LICENSE.txt" "${PROJECT_ROOT}\LICENSE"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "Software\QianmianDSH" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\QianmianDSH" "Version" "${APP_VERSION}"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1

  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
SectionEnd

Section "Uninstall"
  SetShellVarContext current

  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\uninstall.exe"

  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\QianmianDSH"
  RMDir "$INSTDIR"
SectionEnd
