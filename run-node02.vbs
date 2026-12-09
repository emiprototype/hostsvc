' Hidden launcher for hostsvc node-02 (used by Task Scheduler at logon).
Set sh = CreateObject("WScript.Shell")
sh.Run """C:\AI\Qwen-Workspace\vminer\target\release\hostsvc.exe"" --config ""C:\AI\Qwen-Workspace\vminer\config-node02.toml""", 0, False
