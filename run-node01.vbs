' Hidden launcher for hostsvc node-01 (used by Task Scheduler at logon).
Set sh = CreateObject("WScript.Shell")
sh.Run """C:\AI\Qwen-Workspace\vminer\target\release\hostsvc.exe"" --config ""C:\AI\Qwen-Workspace\vminer\config.toml""", 0, False
