# Run on a clean Windows runner. No driver, service registration or elevation.
$ErrorActionPreference = 'Stop'
$source = Join-Path $PSScriptRoot '..\scripts\wireguard-windows'
$errors = $null
[void][Management.Automation.Language.Parser]::ParseFile(
    "$source\install.ps1", [ref]$null, [ref]$errors)
if ($errors) { throw $errors[0] }

$dir = Join-Path $env:TEMP ("Hydra reader " + [guid]::NewGuid())
$exe = Join-Path $dir 'reader.exe'
New-Item -ItemType Directory $dir | Out-Null
try {
    # Keep the test separate from any installed service.
    $name = 'HydraTest' + [guid]::NewGuid().ToString('N')
    $code = [IO.File]::ReadAllText("$source\Reader.cs").Replace('"HydraWireGuardReader"', ('"' + $name + '"'))
    [IO.File]::WriteAllText("$dir\Reader.cs", $code)
    & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /noconfig /r:System.dll /r:System.Core.dll /platform:x64 /optimize+ /r:System.ServiceProcess.dll "/out:$exe" "$dir\Reader.cs"
    if ($LASTEXITCODE) { throw 'Reader compilation failed' }
    foreach ($command in 'show wg0 private-key', 'show wg0 dump', 'show all public-key',
             'show wg0 allowed-ips extra', 'showconf wg0', 'show wg0 public-key') {
        $params = $command.Split(' ')
        $output = & $exe @params
        if ($LASTEXITCODE -ne 1 -or $output) { throw "Unexpected result for $command" }
    }
    # A different account can reserve the name while the service is down.
    # Require rejection before the reader sends a query or trusts any data.
    $acl = [IO.Pipes.PipeSecurity]::new()
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl.AddAccessRule([IO.Pipes.PipeAccessRule]::new($sid, 'ReadWrite,Synchronize', 'Allow'))
    $pipe = [IO.Pipes.NamedPipeServerStream]::new($name, 'InOut', 1, 'Byte', 'Asynchronous', 128, 65536, $acl)
    try {
        $ready = $pipe.WaitForConnectionAsync()
        $info = [Diagnostics.ProcessStartInfo]::new($exe, 'show wg0 public-key')
        $info.UseShellExecute = $false
        $proc = [Diagnostics.Process]::Start($info)
        if (!$ready.Wait(5000)) { throw 'Reader did not connect' }
        if (!$proc.WaitForExit(5000)) { $proc.Kill(); throw 'Reader trusted a user-owned pipe' }
        $first = $pipe.ReadByte()
        if ($proc.ExitCode -ne 1 -or $first -ne -1) { throw "Unexpected response code $($proc.ExitCode) byte $first" }
    } finally { $pipe.Dispose() }
    'WireGuard reader tests passed'
} finally { Remove-Item -LiteralPath $dir -Recurse -Force }
# GitHub Actions propagates the last native exit code, including the expected
# rejection above. Report success only after all assertions and cleanup pass.
$global:LASTEXITCODE = 0
