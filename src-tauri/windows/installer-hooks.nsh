; Hooks for Tauri's NSIS template (bundle.windows.nsis.installerHooks).
;
; Each install keeps the uninstall.exe it was installed with, so this guard is
; in every build since the first Windows release.

; The Microsoft Store build shares the vault in $APPDATA\${BUNDLEID} and leaves
; the marker `.store-install` there. While it exists, the uninstaller never
; deletes the vault, even with "Delete the application data" ticked. A stale
; marker only keeps data. Updates run the uninstaller too: no message then.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} ${FileExists} "$APPDATA\${BUNDLEID}\.store-install"
    StrCpy $DeleteAppDataCheckboxState 0
    ${IfNot} ${Silent}
    ${AndIf} $PassiveMode <> 1
    ${AndIf} $UpdateMode <> 1
      MessageBox MB_OK|MB_ICONINFORMATION "Your journal stays for the Microsoft Store version."
    ${EndIf}
  ${EndIf}
!macroend
