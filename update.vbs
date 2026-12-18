' update.vbs -- one-click GitHub self-update for the hostsvc daemon.
'
' Compares the newest GitHub release tag against the installed.tag marker
' next to %ProgramData%\hostsvc\hostsvc.exe. When the release is newer it
' downloads the Windows asset, swaps it in (exe -> .old, .new -> exe),
' writes the new tag back and kills the daemon -- the Startup VBS watchdog
' loop restarts the new image within seconds.
'
' Every outcome also lands in %TEMP%\hostsvc-update.log so a school PC
' with suppressed dialogs still leaves evidence.

Option Explicit

Const API_URL  = "https://api.github.com/repos/emiprototype/hostsvc/releases/latest"
Const REPO     = "emiprototype/hostsvc"
Const ASSET    = "hostsvc-x86_64-pc-windows-msvc.exe"
Const MAX_SIZE = 67108864 ' 64 MiB cap, same as the Rust updater.

Dim fso, shell, logPath
Set fso   = CreateObject("Scripting.FileSystemObject")
Set shell = CreateObject("WScript.Shell")
logPath   = shell.ExpandEnvironmentStrings("%TEMP%") & "\hostsvc-update.log"

Dim dir, exePath, markerPath, oldPath, pendingPath
dir        = shell.ExpandEnvironmentStrings("%ProgramData%") & "\hostsvc"
exePath    = dir & "\hostsvc.exe"
markerPath = dir & "\installed.tag"
oldPath    = dir & "\hostsvc.exe.old"
pendingPath = dir & "\hostsvc.exe.new"

' --- preconditions ---------------------------------------------------------
If Not fso.FileExists(exePath) Then
    Fail "Demona net (" & exePath & "). Zapustite start.vbs."
End If

Dim cur
cur = "0.0.0"
If fso.FileExists(markerPath) Then
    Dim mf: Set mf = fso.OpenTextFile(markerPath, 1)
    cur = Trim(mf.ReadLine)
    mf.Close
    If cur = "" Then cur = "0.0.0"
End If

' --- fetch the newest release tag ------------------------------------------
' NB: ServerXMLHTTP, not the browser-style XMLHTTP: the latter stumbles on
' the github.com -> release-assets.githubusercontent.com redirect
' (Access denied / bogus 404) while the server variant just works.
Dim http, tag
Set http = CreateObject("MSXML2.ServerXMLHTTP.6.0")
On Error Resume Next
http.Open "GET", API_URL, False
http.setRequestHeader "User-Agent", "hostsvc-update.vbs"
http.Send
If Err.Number <> 0 Then Fail "GitHub nedostupen: " & Err.Description
Err.Clear
If http.Status <> 200 Then Fail "GitHub API: HTTP " & http.Status
On Error GoTo 0

Dim re, m
Set re = New RegExp
re.Pattern = """tag_name""\s*:\s*""([^""]+)"""
re.Global = False
Set m = re.Execute(http.responseText)
If m.Count = 0 Then Fail "v otvete API net tag_name."
tag = Trim(m(0).SubMatches(0))
Log "API ok, parsed tag: [" & tag & "]"

' --- compare ----------------------------------------------------------------
If CompareVersions(tag, cur) <= 0 Then
    Log "up to date: " & cur & " (latest " & tag & ")"
    MsgBox "Uzhe aktual'no: " & cur & " (najnovij release: " & tag & ")", 64, "hostsvc"
    WScript.Quit 0
End If

' --- download ----------------------------------------------------------------
Dim url
url = "https://github.com/" & REPO & "/releases/download/" & tag & "/" & ASSET
Log "asset url: [" & url & "]"
Set http = CreateObject("MSXML2.ServerXMLHTTP.6.0")
On Error Resume Next
http.Open "GET", url, False
http.setRequestHeader "User-Agent", "hostsvc-update.vbs"
http.Send
If Err.Number <> 0 Then Fail "Skachivanie ne udalos': " & Err.Description
Err.Clear
If http.Status <> 200 Then Fail "Asset: HTTP " & http.Status & " (net collect " & ASSET & "?) "
On Error GoTo 0

Dim st: Set st = CreateObject("ADODB.Stream")
st.Type = 1 ' binary
st.Open
st.Write http.responseBody
st.SaveToFile pendingPath, 2 ' overwrite
st.Close

Dim sz: sz = fso.GetFile(pendingPath).Size
If sz = 0 Then Fail "Pustyj asset (" & ASSET & ")."
If sz > MAX_SIZE Then Fail "Asset bolshe 64 MiB (" & sz & " bytes)."

' --- swap ---------------------------------------------------------------------
If fso.FileExists(oldPath) Then fso.DeleteFile oldPath
fso.MoveFile exePath, oldPath      ' allowed while the daemon runs
fso.MoveFile pendingPath, exePath

Dim mf2: Set mf2 = fso.OpenTextFile(markerPath, 2, True)
mf2.Write tag
mf2.Close

Log "swapped " & cur & " -> " & tag & " (" & sz & " bytes), killing daemon"

' The watchdog loop in Startup\hostsvc.vbs restarts the new image.
shell.Run "taskkill /F /IM hostsvc.exe", 0, True

' .old is now orphaned (the daemon died, its handle is gone): clean up.
If fso.FileExists(oldPath) Then fso.DeleteFile oldPath

MsgBox "Obnovleno: " & cur & " -> " & tag & ". Daemon perezapustitsya cherez sekundy.", 64, "hostsvc"

' --- helpers ------------------------------------------------------------------

Sub Fail(msg)
    Log "FAIL: " & msg
    MsgBox msg, 48, "hostsvc update"
    WScript.Quit 1
End Sub

Sub Log(msg)
    Dim t: Set t = fso.OpenTextFile(logPath, 8, True)
    t.WriteLine Now & "  " & msg
    t.Close
End Sub

' Numeric semver comparison; leading "v"/"V" stripped, missing components
' count as 0. Returns 1 when a > b, -1 when a < b, 0 when equal.
' NB: ByVal everywhere -- VBScript passes ByRef by default, so ParseTriple's
' v-stripping would otherwise rewrite the caller's tag in place and the
' download URL would lose its "v" prefix (404 from GitHub).
Function CompareVersions(ByVal a, ByVal b)
    CompareVersions = CompareTuple(ParseTriple(a), ParseTriple(b))
End Function

Function ParseTriple(ByVal s)
    Dim t, i, parts
    s = Trim(s)
    If Len(s) > 0 Then
        Dim c1: c1 = Left(s, 1)
        If c1 = "v" Or c1 = "V" Then s = Mid(s, 2)
    End If
    parts = Split(s, ".")
    t = Array(0, 0, 0)
    For i = 0 To 2
        If UBound(parts) >= i Then t(i) = DigitsOnly(parts(i))
    Next
    ParseTriple = t
End Function

Function DigitsOnly(ByVal s)
    Dim j, c, out: out = ""
    For j = 1 To Len(s)
        c = Mid(s, j, 1)
        If c >= "0" And c <= "9" Then out = out & c
    Next
    If out = "" Then out = "0"
    DigitsOnly = CLng(out)
End Function

Function CompareTuple(a, b)
    Dim i
    For i = 0 To 2
        If a(i) > b(i) Then CompareTuple = 1 : Exit Function
        If a(i) < b(i) Then CompareTuple = -1 : Exit Function
    Next
    CompareTuple = 0
End Function