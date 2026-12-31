// Keep login service identifiers stable across upgrades. Only remove entries
// bearing the original installer marker. All three managers run as the user.
#[cfg(unix)]
use super::private_file;
use super::Install;
#[cfg(unix)]
use crate::proc::read_stdout as read_process;
use anyhow::{ensure, Context, Result};
#[cfg(target_os = "linux")]
use std::env;
#[cfg(unix)]
use std::fs;

const MARKER: &str = "Managed by hydra-client";

#[cfg(any(target_os = "macos", test))]
const LABEL: &str = "local.hydra.client";

#[cfg(any(target_os = "macos", test))]
fn plist(exe: &str, dir: &str) -> String {
    let xml = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- {MARKER} -->
<plist version="1.0"><dict>
<key>Label</key><string>{LABEL}</string>
<key>ProgramArguments</key><array><string>{}</string><string>worker</string></array>
<key>WorkingDirectory</key><string>{}</string>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
<key>ThrottleInterval</key><integer>10</integer>
</dict></plist>
"#,
        xml(exe),
        xml(dir)
    )
}

#[cfg(target_os = "macos")]
fn manage(install: &Install, start: bool, exe: &str, dir: &str) -> Result<()> {
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    let service = format!("{domain}/{LABEL}");
    let folder = install.home.join("Library/LaunchAgents");
    let file = folder.join(format!("{LABEL}.plist"));
    let launch = |args: &[&str]| read_process("launchctl", args, 15);
    let exists = file.try_exists()?;
    let owned = exists && fs::read_to_string(&file)?.contains("<!-- Managed by hydra-client -->");
    ensure!(
        scheduler::network::may_change_service(exists, owned),
        "Another installation owns this LaunchAgent"
    );
    if exists {
        if launch(&["print", &service]).is_ok() {
            launch(&["bootout", &service])?;
        }
        fs::remove_file(&file)?;
    }
    if start {
        fs::create_dir_all(folder)?;
        private_file(&file, plist(exe, dir).as_bytes())?;
        launch(&[
            "bootstrap",
            &domain,
            file.to_str().context("Invalid service path")?,
        ])?;
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn unit(exe: &str, dir: &str) -> String {
    // ':' disables variable expansion. Double percent signs for specifiers.
    let executable = serde_json::to_string(&exe.replace('%', "%%")).unwrap();
    format!(
        "# {MARKER}
[Unit]
Description=Hydra client

[Service]
WorkingDirectory={}
ExecStart=:{executable} worker
Restart=always
RestartSec=10

[Install]
WantedBy=default.target
",
        dir.replace('%', "%%")
    )
}

#[cfg(target_os = "linux")]
fn manage(install: &Install, start: bool, exe: &str, dir: &str) -> Result<()> {
    let folder = env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| install.home.join(".config"))
        .join("systemd/user");
    let name = "hydra-client.service";
    let file = folder.join(name);
    let systemctl = |args: &[&str]| read_process("systemctl", args, 30);
    let exists = file.try_exists()?;
    let owned = exists && fs::read_to_string(&file)?.starts_with("# Managed by hydra-client\n");
    ensure!(
        scheduler::network::may_change_service(exists, owned),
        "Another installation owns this systemd unit"
    );
    if exists {
        systemctl(&["--user", "disable", "--now", name])?;
        fs::remove_file(&file)?;
        systemctl(&["--user", "daemon-reload"])?;
    }
    if start {
        fs::create_dir_all(folder)?;
        private_file(&file, unit(exe, dir).as_bytes())?;
        systemctl(&["--user", "daemon-reload"])?;
        systemctl(&["--user", "enable", "--now", name])?;
    }
    Ok(())
}

// Task Scheduler may report Ready before the worker has exited. Wait for both
// signals before the installer swaps directories. Uninstall may run from the
// installed executable itself, so exclude the calling process.
#[cfg(any(windows, test))]
fn task(start: bool, exe: &str, dir: &str) -> String {
    let caller = std::process::id();
    let image = exe.replace('\'', "''");
    let mut script = format!(
        r#"$ErrorActionPreference='Stop'
$me=[Security.Principal.WindowsIdentity]::GetCurrent()
$name='Hydra Client '+$me.User.Value
$marker='{MARKER}'
$old=Get-ScheduledTask -TaskPath '\' -TaskName $name -ErrorAction SilentlyContinue
if($old){{
  if($old.Description -ne $marker){{ throw 'Another task owns this name' }}
  Stop-ScheduledTask -InputObject $old
  $timer=[Diagnostics.Stopwatch]::StartNew()
  while($true){{
    $current=Get-ScheduledTask -TaskPath '\' -TaskName $name
    if($current.Description -ne $marker){{ throw 'Another task owns this name' }}
    $worker=Get-Process -Name hydra -ErrorAction SilentlyContinue | Where-Object {{ $_.Id -ne {caller} -and $_.Path -eq '{image}' }}
    if($current.State -notin 'Running','Queued' -and !$worker){{ break }}
    if($timer.Elapsed.TotalSeconds -ge 15){{ throw 'Timed out waiting for the Hydra worker to stop' }}
    Start-Sleep -Milliseconds 100
  }}
  Unregister-ScheduledTask -InputObject $current -Confirm:$false
}}
"#
    );
    if start {
        script += &format!(
            r#"$a=New-ScheduledTaskAction -Execute '{}' -Argument 'worker' -WorkingDirectory '{}'
$t=New-ScheduledTaskTrigger -AtLogOn -User $me.Name
$p=New-ScheduledTaskPrincipal -UserId $me.Name -LogonType Interactive -RunLevel Limited
$s=New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew -StartWhenAvailable
Register-ScheduledTask -TaskName $name -Action $a -Trigger $t -Principal $p -Settings $s -Description $marker | Out-Null
Start-ScheduledTask -TaskName $name
"#,
            image,
            dir.replace('\'', "''")
        );
    }
    script
}

#[cfg(windows)]
fn manage(_: &Install, start: bool, exe: &str, dir: &str) -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let script = format!(
        "try {{\n{}\n}} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}",
        task(start, exe, dir)
    );
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-EncodedCommand",
        &STANDARD.encode(bytes),
    ]);
    let out = crate::proc::run_bounded(&mut cmd, None, std::time::Duration::from_secs(30), 4096)?;
    ensure!(
        out.status.success(),
        "Task Scheduler failed: {}",
        crate::proc::first_line(&out.stderr)
    );
    Ok(())
}

pub(super) fn set(install: &Install, start: bool) -> Result<()> {
    let exe = install.binary();
    let exe = exe.to_str().context("Invalid executable path")?;
    let dir = install.dir.to_str().context("Invalid working directory")?;
    ensure!(!dir.contains(['\r', '\n']), "Invalid working directory");
    manage(install, start, exe, dir)
        .context("Check the per-user login service and the signed-in desktop session")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_definitions_quote_paths_and_use_interactive_accounts() {
        let path = "/path with % & '";
        assert!(plist(path, path).contains("&amp;"));
        assert!(unit(path, path).contains("ExecStart=:\"/path with %% & '\" worker"));
        let command = task(true, path, path);
        assert!(command.contains("RunLevel Limited") && command.contains(" & '''"));
        assert!(!task(false, path, path).contains("New-ScheduledTaskAction"));
    }
}
