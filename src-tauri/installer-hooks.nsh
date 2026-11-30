; 折小页 NSIS 安装器钩子（tauri.conf.json -> bundle.windows.nsis.installerHooks）
; 注意：运行时 tauri-plugin-autostart 写的注册表值名 = package_info().name（"折小页"），
; 这里写同名同键，保证安装时勾选与运行时右键菜单开关状态互通。
;
; 卸载确认页的"删除数据"复选框由 Tauri 模板自带（默认不勾选）：
;   勾选后模板删除 $APPDATA\${BUNDLEID} 与 $LOCALAPPDATA\${BUNDLEID}（含任务/配置/指针文件）。
; 本钩子补充：若用户切换过数据位置（指针文件 data-location.txt 指向自定义目录），
;   勾选删除时连自定义目录一并删除（带防误删保护）。
; 复选框文案在 nsis-lang/SimpChinese.nsh 中定制（经 tauri.conf customLanguageFiles 接入）。

!include "StrFunc.nsh"
${UnStrTrimNewLines}

Var ZxyCustomDataDir ; 自定义数据目录（PREUNINSTALL 读指针得到，空串表示未切换过）

!macro NSIS_HOOK_POSTINSTALL
  MessageBox MB_YESNO|MB_ICONQUESTION "安装完成。是否让折小页开机自动启动？$\n$\n(选[是]写入当前用户启动项，可随时在挂件右键菜单中取消)" IDYES autostart_yes
    Goto autostart_done
  autostart_yes:
    ; 必须用模板提供的 ${MAINBINARYNAME}（= Cargo 包名 zhexiaoye）。
    ; 早期这里写死 "$INSTDIR\折小页.exe"，与实际产物名不符，装完自启项指向不存在的文件，
    ; 重启后静默失效——表现为"勾选了开机启动但开机没起来"。
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "折小页" "$INSTDIR\${MAINBINARYNAME}.exe"
  autostart_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; 卸载时清理开机启动项（两种可能的值名都清，防改名残留）
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "折小页"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "zhexiaoye"

  ; 预读数据位置指针（此刻 %APPDATA%\${BUNDLEID} 还没被删）
  StrCpy $ZxyCustomDataDir ""
  ClearErrors
  FileOpen $0 "$APPDATA\${BUNDLEID}\data-location.txt" r
  ${IfNot} ${Errors}
    FileRead $0 $1
    FileClose $0
    ${UnStrTrimNewLines} $ZxyCustomDataDir $1 ; 去掉尾部换行
    ; 指针内容为空则视为未切换（与 main.rs data_current_dir 逻辑一致）
    ${If} $ZxyCustomDataDir == ""
      StrCpy $ZxyCustomDataDir ""
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; 仅当用户勾选了"删除用户数据"才清理自定义数据目录
  ${If} $DeleteAppDataCheckboxState = 1
    ${AndIf} $ZxyCustomDataDir != ""
      ; 防误删保护 1：盘符根路径（形如 C:\）不删
      StrCpy $0 "$ZxyCustomDataDir" 1 1 ; 第 2 个字符
      StrCpy $1 "$ZxyCustomDataDir" 1 2 ; 第 3 个字符
      ${IfNot} $0 == ":"
        ${OrIfNot} $1 == "\"
          ; 防误删保护 2：不等于安装目录、不等于默认数据目录
          ${IfNot} $ZxyCustomDataDir == "$INSTDIR"
            ${AndIfNot} $ZxyCustomDataDir == "$APPDATA\${BUNDLEID}"
              RmDir /r "$ZxyCustomDataDir"
          ${EndIf}
      ${EndIf}
  ${EndIf}
!macroend
