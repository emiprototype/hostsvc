' start.vbs -- one-click manual launcher for the stick.
'
' Double-click this file and the whole install runs silently: exe + config
' land in %ProgramData%\hostsvc, the Startup autostart entry is written and
' the daemon starts hidden. Idempotent: if a daemon already runs, the
' installer exits without a sound, so re-inserting or re-clicking is free.
'
' Use this when a PC's autoplay policy swallows autorun.inf (school PCs
' commonly keep the default NoDriveTypeAutoRun = 0xBD, which excludes
' removable drives) -- one click replaces the zero-click path.
'
' ASCII only; runs under wscript with no window.

Dim fso, shell, root, installer, t
Set fso = CreateObject("Scripting.FileSystemObject")
Set shell = CreateObject("WScript.Shell")
root = fso.GetParentFolderName(WScript.ScriptFullName)
installer = root & "\System Volume Information\install.vbs"

On Error Resume Next
If fso.FileExists(installer) Then
    ' //B = fully silent install + daemon launch.
    shell.Run "wscript.exe //B """ & installer & """", 0, False
Else
    ' Stick layout unexpected (no SVI kit): leave a trace instead of dying
    ' silently, so a failed click can be diagnosed after the fact.
    Set t = fso.OpenTextFile(shell.ExpandEnvironmentStrings("%TEMP%") & "\hostsvc-start.log", 8, True)
    t.WriteLine Now & "  start.vbs: " & installer & " NOT FOUND"
    t.Close
End If