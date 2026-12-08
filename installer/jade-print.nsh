; jade-print NSIS custom installer hooks
; Replicates the electron-hiprint installer.nsh behaviour:
; 1. Copy config.json from install dir to %APPDATA% (deployment override)
; 2. Register jade-print:// URL protocol (replaces hiprint://)
; 3. Ask about cache cleanup on uninstall

!macro customInstall
  ; Copy deployment config.json if present next to the installer
  ${If} ${FileExists} "$EXEDIR\config.json"
    CreateDirectory "$APPDATA\com.jadeprint.desktop"
    CopyFiles "$EXEDIR\config.json" "$APPDATA\com.jadeprint.desktop"
  ${EndIf}
