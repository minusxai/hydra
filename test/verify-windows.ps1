# Use the SDK's signed tool as a real, timestamped fixture on the Windows runner.
$ErrorActionPreference = 'Stop'
$verify = Join-Path $PSScriptRoot '..\scripts\verify-windows.ps1'
$fixture = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
    Sort-Object FullName -Descending | Select-Object -First 1
if (!$fixture) { throw 'Windows SDK missing' }

function Assert-Rejected([string]$Path) {
    try { & $verify $Path }
    catch {
        if ($_.Exception.Message -like 'Expected a valid, timestamped Authenticode signature*') { return }
        throw
    }
    throw 'Accepted an invalid signature or unexpected publisher'
}

$oldSubject = $env:EXPECTED_SUBJECT
$copy = Join-Path $env:RUNNER_TEMP ("test-" + [guid]::NewGuid() + ".exe")
try {
    $env:EXPECTED_SUBJECT = 'CN=Wrong Publisher'
    Assert-Rejected $fixture.FullName
    $env:EXPECTED_SUBJECT = (Get-AuthenticodeSignature $fixture.FullName).SignerCertificate.Subject
    & $verify $fixture.FullName
    $bytes = [IO.File]::ReadAllBytes($fixture.FullName)
    $bytes[4096] = $bytes[4096] -bxor 1
    [IO.File]::WriteAllBytes($copy, $bytes)
    Assert-Rejected $copy
} finally {
    $env:EXPECTED_SUBJECT = $oldSubject
    Remove-Item -LiteralPath $copy -Force -ErrorAction SilentlyContinue
}
