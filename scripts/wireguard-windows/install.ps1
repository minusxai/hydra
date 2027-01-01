#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding(DefaultParameterSetName='Install')]
param(
    [Parameter(Mandatory,ParameterSetName='Install')][string]$Interface,
    [Parameter(Mandatory,ParameterSetName='Install')][string]$Account,
    [Parameter(Mandatory,ParameterSetName='Remove')][switch]$Uninstall
)
$ErrorActionPreference = 'Stop'
if (![Environment]::Is64BitProcess) { throw 'Use 64-bit Windows PowerShell.' }
$name = 'HydraWireGuardReader'
$dir = Join-Path $env:ProgramFiles 'Hydra WireGuard Reader'
$exe = Join-Path $dir 'hydra-wg-read.exe'
$service = Get-CimInstance Win32_Service -Filter "Name='$name'"
if ($Uninstall) {
    if (!$service -or !$service.PathName -or
        !$service.PathName.StartsWith("`"$exe`" service ", [StringComparison]::OrdinalIgnoreCase) -or
        !(Test-Path -LiteralPath $dir -PathType Container) -or
        ((Get-Item -LiteralPath $dir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Expected an existing Hydra WireGuard Reader installation.'
    }
    Stop-Service -Name $name
    if ($service.ProcessId) { Wait-Process -Id $service.ProcessId -Timeout 5 -ErrorAction SilentlyContinue }
    # Keep the service registered if the executable is still in use so
    # that removal can be retried after the clients exit.
    if (Test-Path -LiteralPath $exe) { Remove-Item -LiteralPath $exe -Force }
    & "$env:SystemRoot\System32\sc.exe" delete $name
    if ($LASTEXITCODE) { throw 'Failed to remove reader service.' }
    [IO.Directory]::Delete($dir) # Never remove unrelated files.
    return
}
if ($service -or (Test-Path -LiteralPath $dir)) { throw 'Reader already exists. Uninstall it before changing the account or tunnel.' }
if ($Interface -cnotmatch '\A[A-Za-z0-9][A-Za-z0-9._-]{0,62}\z' -or $Interface -in 'all','interfaces') {
    throw 'Use the exact WireGuard tunnel name without spaces.'
}
$sid = [Security.Principal.NTAccount]::new($Account).Translate([Security.Principal.SecurityIdentifier])
$user = Get-LocalUser -SID $sid
if (!$user.Enabled) { throw 'Choose an enabled local user.' }
$wg = Join-Path $env:ProgramFiles 'WireGuard\wg.exe'
if (!(Test-Path -LiteralPath $wg -PathType Leaf) -or (Get-AuthenticodeSignature -LiteralPath $wg).Status -ne 'Valid') { throw 'Install signed WireGuard for Windows first.' }
foreach ($field in 'public-key','allowed-ips') {
    & $wg show $Interface $field | Out-Null
    if ($LASTEXITCODE) { throw 'Check the tunnel name and start WireGuard before installing.' }
}
# Use the system compiler and the protected Program Files directory. Only
# remove files created here, and leave any existing installation untouched.
New-Item -ItemType Directory -Path $dir | Out-Null
$created = $false
try {
    & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /noconfig /r:System.dll /r:System.Core.dll /platform:x64 /optimize+ /r:System.ServiceProcess.dll "/out:$exe" "$PSScriptRoot\Reader.cs"
    if ($LASTEXITCODE) { throw 'Could not build the reader.' }
    $command = "`"$exe`" service $Interface $($sid.Value)"
    New-Service -Name $name -DisplayName 'Hydra WireGuard Reader' -BinaryPathName $command -StartupType Automatic | Out-Null
    $created = $true
    & "$env:SystemRoot\System32\sc.exe" failure $name reset= 86400 actions= restart/5000/restart/5000/restart/5000 | Out-Null
    if ($LASTEXITCODE) { throw 'Could not configure service recovery.' }
    Start-Service -Name $name
    Write-Output "Installed reader for $Account on $Interface. Add --cli `"$exe`" to the Hydra network setup command."
} catch {
    if ($created) {
        Stop-Service -Name $name -ErrorAction SilentlyContinue
        & "$env:SystemRoot\System32\sc.exe" delete $name | Out-Null
    }
    try {
        if (Test-Path -LiteralPath $exe) { Remove-Item -LiteralPath $exe -Force }
        [IO.Directory]::Delete($dir)
    } catch { Write-Warning "Check $dir for leftover installation files." }
    throw
}
