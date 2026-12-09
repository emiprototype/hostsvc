' Hidden launcher for hostsvc node-03 (used by Startup folder at logon).
Set sh = CreateObject("WScript.Shell")
sh.Run """C:\AI\Qwen-Workspace\vminer\target\release\hostsvc.exe"" --config ""C:\AI\Qwen-Workspace\vminer\config-test.toml""", 0, False