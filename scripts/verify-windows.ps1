# Publisher names are stable across rotations of short-lived signing certificates.
param([Parameter(Mandatory = $true)][string]$File)
$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($env:EXPECTED_SUBJECT)) { throw 'Missing Windows publisher subject' }
$signature = Get-AuthenticodeSignature -LiteralPath $File
if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
    $signature.SignerCertificate.Subject -cne $env:EXPECTED_SUBJECT -or
    !$signature.TimeStamperCertificate) {
    throw 'Expected a valid, timestamped Authenticode signature from the configured publisher'
}
$tool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
    Sort-Object FullName -Descending | Select-Object -First 1
if (!$tool) { throw 'Windows SDK SignTool missing' }
& $tool.FullName verify /pa /tw /q $File
if ($LASTEXITCODE -ne 0) { throw 'SignTool verification failed' }
