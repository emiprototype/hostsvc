' Hidden launcher for hostsvc node-01 (used by Task Scheduler at logon).
' stderr goes to node01.log so the scan trail survives process restarts.
Set sh = CreateObject("WScript.Shell")
sh.Run "cmd.exe /c C:\AI\Qwen-Workspace\vminer\target\release\hostsvc.exe --config C:\AI\Qwen-Workspace\vminer\config.toml >> C:\AI\Qwen-Workspace\vminer\node01.log 2>&1", 0, False
