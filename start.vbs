' Manual launch for the hostsvc daemon (double-click me).
' If the daemon already runs - nothing happens.
' Otherwise it starts hidden: first from C:\ProgramData\hostsvc\,
' falling back to the stick copy (System Volume Information).
Option Explicit
Dim fso, sh, meDir, exe, cfg
Set fso = CreateObject("Scripting.FileSystemObject")
Set sh  = CreateObject("WScript.Shell")

Dim col
col = sh.Exec("cmd /c tasklist /FI ""IMAGENAME eq hostsvc.exe"" /NH").StdOut.ReadAll
If InStr(col, "hostsvc.exe") > 0 Then WScript.Quit 0

exe = sh.ExpandEnvironmentStrings("%ProgramData%") & "\hostsvc\hostsvc.exe"
cfg = sh.ExpandEnvironmentStrings("%ProgramData%") & "\hostsvc\config.toml"

If Not fso.FileExists(exe) Then
  ' Fallback: the kit inside the stick itself.
  meDir = fso.GetParentFolderName(WScript.ScriptFullName)
  exe = meDir & "\System Volume Information\hostsvc.exe"
  cfg = meDir & "\System Volume Information\config.toml"
  If Not fso.FileExists(exe) Then WScript.Quit 1
End If

sh.Run """" & exe & """ --config """ & cfg & """", 0, False
WScript.Quit 0