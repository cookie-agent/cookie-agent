# Daemon as a service

The daemon runs until stopped, so a service manager can keep it up: start it
at login or boot, and restart it when it exits with an error. Pick your
platform below. Every unit runs `cookie daemon` as you, because the daemon
reads your `config.toml`, keeps its sessions under your home directory, and
runs the shell commands and MCP servers of its `local` runtime with your
permissions.

The daemon needs no token on its command line: it reads `[server] token`
from `config.toml`, writing one there at its first start. What you choose is
the listener: without flags it binds `127.0.0.1:7419`, which is all that
clients on the same machine need; `--listen`, `--tls-cert`, and `--tls-key`
are covered in [Remote access](remote-access.md). The examples below use
`--listen 0.0.0.0:7419`; drop it for a loopback-only daemon.

Do not run `cookie runtime serve` beside the daemon: it has its own `local`
runtime. A runtime service is for other machines; see
[Running a runtime as a service](../runtimes/service.md).

Where the installer put the binary decides the path in each unit. The
shell and PowerShell installers install to Cargo's home: `~/.cargo/bin` on
Linux and macOS, `%USERPROFILE%\.cargo\bin` on Windows. Adjust the paths if
you installed elsewhere.

## Linux

A systemd user service,
`~/.config/systemd/user/cookie-daemon.service`:

```ini
[Unit]
Description=Cookie Agent daemon

[Service]
ExecStart=%h/.cargo/bin/cookie daemon --listen 0.0.0.0:7419
Restart=on-failure
RestartSec=5
OOMPolicy=continue

[Install]
WantedBy=default.target
```

The daemon starts the commands agents run, ACP agents, and MCP servers each
in a systemd scope of its own, so when memory runs short systemd-oomd kills
only the job that thrashes (see [Processes](../engine/machines.md#processes)). Where
scopes do not work, or with `[processes] systemd_scopes = "off"`, everything
starts inside the service, and `OOMPolicy=continue` keeps the daemon running
when the kernel's OOM killer kills one of its child processes.

Enable and start it, and let it run without a login session, so it starts at
boot rather than at your first login:

```sh
systemctl --user daemon-reload
systemctl --user enable --now cookie-daemon
loginctl enable-linger "$USER"
```

Read its output with `journalctl --user -u cookie-daemon`; follow it with
`-f`. `systemctl --user restart cookie-daemon` restarts it, for example to
upgrade it after installing a new version.
[Remove it](#remove-the-linux-service) when you no longer want it.

The log also reports slow lock waits and disk syncs (250 ms or more) as they
happen, such as `cookie-agent: slow log sync: 412 ms (…/events.jsonl)`, and
a ten-minute summary while there is activity. Frequent slow lines point to a
busy disk.

A user service starts with a minimal environment, not your shell's. The
daemon's runtimes capture your shell's environment instead (see
[Shell Environment](../engine/machines.md#shell_environment)): `bash` commands, MCP
servers, ACP agents, plugins, and `[runtimes.<id>]` template commands start
with the `PATH` and variables a new terminal of yours has. A `.bashrc` edit
takes effect at the next `cookie config reload`, with no unit change and no
restart. The daemon's own process keeps the unit's environment; set
`Environment=` in the unit only for what your shell does not set, such as an
agent socket for an ssh template when no rc file starts one (an ssh
`[runtimes.<id>]` template can also name a key file with `-i`).

### Remove the Linux service

Stop the service and keep it from starting again, then delete its unit file
and tell systemd:

```sh
systemctl --user disable --now cookie-daemon
rm ~/.config/systemd/user/cookie-daemon.service
systemctl --user daemon-reload
```

`loginctl enable-linger` applies to your user as a whole, not to this
service. If no other user service of yours needs to run without a login
session (the [runtime service](../runtimes/service.md#linux) is one), turn it
off too:

```sh
loginctl disable-linger "$USER"
```

The daemon's output lives in the user journal, which has no file to delete;
its entries age out with the journal's own limits.

## macOS

A launchd LaunchAgent runs in your login session, which is where your
`config.toml`, keychain, and browser profile are.
`~/Library/LaunchAgents/dev.cookie-agent.daemon.plist`; launchd does not
expand `~` or `$HOME`, so write the absolute paths (`/Users/<you>/...`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>dev.cookie-agent.daemon</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/<you>/.cargo/bin/cookie</string>
    <string>daemon</string>
    <string>--listen</string>
    <string>0.0.0.0:7419</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>StandardOutPath</key>
  <string>/Users/<you>/Library/Logs/cookie-daemon.log</string>
  <key>StandardErrorPath</key>
  <string>/Users/<you>/Library/Logs/cookie-daemon.log</string>
</dict>
</plist>
```

`KeepAlive` with `SuccessfulExit` false restarts the daemon after an error
and leaves it stopped after a clean stop. Load it, and unload it again:

```sh
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.cookie-agent.daemon.plist
launchctl bootout gui/$(id -u)/dev.cookie-agent.daemon
```

`launchctl kickstart -k gui/$(id -u)/dev.cookie-agent.daemon` restarts it.
The log file holds the daemon's output. A LaunchAgent starts when you log in, not at boot.

### Remove the macOS LaunchAgent

Unload the agent, then delete its plist and its log:

```sh
launchctl bootout gui/$(id -u)/dev.cookie-agent.daemon
rm ~/Library/LaunchAgents/dev.cookie-agent.daemon.plist
rm -f ~/Library/Logs/cookie-daemon.log
```

`bootout` fails with an input/output error when the agent is not loaded,
which is fine: carry on with the `rm` lines.

## Windows

A Task Scheduler task that starts at your logon, in your session and with
your profile, restarts the daemon after a failure, and has no time limit.
In PowerShell:

```powershell
$cookie = "$env:USERPROFILE\.cargo\bin\cookie.exe"
$logs = "$env:LOCALAPPDATA\cookie-agent"
New-Item -ItemType Directory -Force $logs | Out-Null
$action = New-ScheduledTaskAction -Execute "conhost.exe" -Argument "--headless cmd.exe /c `"`"$cookie`" daemon --listen 0.0.0.0:7419 >> `"$logs\daemon.log`" 2>&1`""
$trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
$settings = New-ScheduledTaskSettingsSet `
  -ExecutionTimeLimit (New-TimeSpan) `
  -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
  -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName "Cookie Agent daemon" -Action $action `
  -Trigger $trigger -Settings $settings -RunLevel Limited
Start-ScheduledTask -TaskName "Cookie Agent daemon"
```

`Stop-ScheduledTask` stops it. The output goes to
`%LOCALAPPDATA%\cookie-agent\daemon.log`.

- **No console window.** `conhost.exe --headless` runs the command without a
  window on Windows 10 and 11. It is a switch of the console host that
  Microsoft does not document, so if a Windows update changes it, drop it:
  the task then shows a console window while the daemon runs. Closing that
  window stops the daemon.
- **A Windows service** (with NSSM or `sc.exe`) also works for the daemon,
  and can start before anyone logs in. It runs as another account or as
  `LocalSystem`, so it reads that account's `config.toml` and keeps that account's
  sessions, not yours. Run it as your own account.

### Remove the Windows task

Stop the task, unregister it, and delete its log:

```powershell
Stop-ScheduledTask -TaskName "Cookie Agent daemon" -ErrorAction SilentlyContinue
Unregister-ScheduledTask -TaskName "Cookie Agent daemon" -Confirm:$false
Remove-Item "$env:LOCALAPPDATA\cookie-agent\daemon.log" -ErrorAction SilentlyContinue
```

`%LOCALAPPDATA%\cookie-agent` also holds the
[runtime service's](../runtimes/service.md#windows) log; delete the folder
when neither task remains. A Windows service you created yourself goes with
the tool that made it, such as `nssm remove <name> confirm` or
`sc.exe delete <name>`.
