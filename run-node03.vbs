' Hidden launcher for hostsvc node-03 (used by Startup folder at logon).
Set sh = CreateObject("WScript.Shell")
sh.Run "cmd.exe /c C:\AI\Qwen-Workspace\vminer\target\release\hostsvc.exe --config C:\AI\Qwen-Workspace\vminer\config-test.toml >> C:\AI\Qwen-Workspace\vminer\node03.log 2>&1", 0, False
