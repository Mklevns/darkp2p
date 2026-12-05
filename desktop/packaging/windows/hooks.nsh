; "Send with darkp2p" in Explorer, added by the NSIS installer (Phase D5).
; The same verb, label and command as the app's own Settings switch
; (desktop/os-integration/src/shell.rs), so the two never show twice. The
; installer is per user, so SHCTX is HKCU: the Settings switch can turn it off.
; The Send To shortcut stays a Settings choice.

!macro DARKP2P_SEND_VERB CLASS
  WriteRegStr SHCTX "Software\Classes\${CLASS}\shell\darkp2p.send" "" "Send with darkp2p"
  WriteRegStr SHCTX "Software\Classes\${CLASS}\shell\darkp2p.send" "Icon" '"$INSTDIR\${MAINBINARYNAME}.exe",0'
  WriteRegStr SHCTX "Software\Classes\${CLASS}\shell\darkp2p.send\command" "" '"$INSTDIR\${MAINBINARYNAME}.exe" --send "%1"'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro DARKP2P_SEND_VERB "*"
  !insertmacro DARKP2P_SEND_VERB "Directory"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DeleteRegKey SHCTX "Software\Classes\*\shell\darkp2p.send"
  DeleteRegKey SHCTX "Software\Classes\Directory\shell\darkp2p.send"
!macroend
