; FileTools only bundles the official AWS CLI user MSI as an offline fallback.
; The hook is intentionally idempotent and never uninstalls AWS CLI on removal.
!macro NSIS_HOOK_POSTINSTALL
  ; Run the same manifest/signature/identity gate used by portable startup.
  ; The private mode reuses a compatible CLI or installs the verified MSI.
  ExecWait '"$INSTDIR\FileTools.exe" --filetools-bootstrap-aws-cli' $0
  ${If} $0 != 0
    MessageBox MB_ICONSTOP "AWS CLI verification or installation failed (code $0). If Windows Installer started, see $TEMP\FileTools-aws-cli-install.log. OBS operations remain unavailable until AWS CLI is repaired."
    Abort
  ${EndIf}
!macroend
