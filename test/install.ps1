# Offline Windows test. Use a real zip, tar, SHA-256 and CLI process.
& {
    $ErrorActionPreference = 'Stop'
    $installer = Get-Content -Raw -LiteralPath "$PSScriptRoot\..\docs\install.ps1"
    $root = Join-Path $env:TEMP ("Hydra test " + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $root | Out-Null
    $originalPath = $env:Path
    Set-Variable -Name HOME -Scope Local -Value $root -Force
    if ($HOME -ne $root) { throw 'Failed to isolate HOME' }
    $bin = Join-Path $root '.hydra\bin'
    $zip = 'hydra-v0.4.0-win32-x64.zip'
    $linux = 'hydra-v0.4.0-linux-x64.tar.gz'
    $sums = Join-Path $root 'SHA256SUMS.txt'
    $tar = Join-Path $env:SystemRoot 'System32\tar.exe'

    function curl.exe {
        $url = $args[-1]
        $name = ($url -split '/')[-1]
        if ($url -ne "https://github.com/minusxai/hydra/releases/download/v0.4.0/$name" -or
            $args[-3] -ne '-o' -or ($args -join ' ') -notlike '*--proto =https --proto-redir =https*') {
            throw "Unexpected request for $url"
        }
        Copy-Item -LiteralPath "$root\$name" -Destination $args[-2]
        Set-Variable -Name LASTEXITCODE -Value 0 -Scope 1
    }

    function Assert-Rejected($reason) {
        try {
            Invoke-Expression $installer
            throw "Unexpected success"
        } catch {
            if ($_.Exception.Message -notmatch $reason) { throw }
        }
        foreach ($name in 'hydra.exe', 'hydra-relay-linux') {
            if ((Get-Content -LiteralPath "$bin\$name" -Raw).Trim() -ne 'old') {
                throw "Previous $name was changed"
            }
        }
        if (Get-ChildItem -LiteralPath $bin -Filter '.install.*' -Force) { throw 'Stage left behind' }
    }

    try {
        $compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
        'class Program { static void Main() { System.Console.WriteLine("hydra 0.4.0"); } }' |
            Set-Content -LiteralPath "$root\program.cs" -Encoding ascii
        & $compiler /nologo /target:exe "/out:$root\hydra.exe" "$root\program.cs"
        if ($LASTEXITCODE -ne 0) { throw 'Fixture build failed' }
        'relay' | Set-Content -LiteralPath "$root\hydra"
        & $tar -acf "$root\$zip" -C $root hydra.exe
        if ($LASTEXITCODE -ne 0) { throw 'Creating zip failed' }
        & $tar -czf "$root\$linux" -C $root hydra
        if ($LASTEXITCODE -ne 0) { throw 'Creating tar failed' }
        $hashes = foreach ($name in $zip, $linux) {
            (Get-FileHash -LiteralPath "$root\$name").Hash.ToLowerInvariant() + "  $name"
        }
        New-Item -ItemType Directory -Path $bin -Force | Out-Null
        'keep' | Set-Content -LiteralPath "$root\.hydra\config-worker.json"
        'old' | Set-Content -LiteralPath "$bin\hydra.exe", "$bin\hydra-relay-linux"
        $hashes[0] | Set-Content -LiteralPath $sums
        Assert-Rejected 'Missing or invalid checksum'
        ($hashes + $hashes) | Set-Content -LiteralPath $sums
        Assert-Rejected 'Missing or invalid checksum'
        foreach ($name in $zip, $linux) {
            $hashes | Set-Content -LiteralPath $sums
            Copy-Item -LiteralPath "$root\$name" -Destination "$root\$name.bak"
            Add-Content -LiteralPath "$root\$name" -Value 'broken'
            Assert-Rejected 'Checksum mismatch'
            Copy-Item -LiteralPath "$root\$name.bak" -Destination "$root\$name" -Force
        }
        $lock = [IO.File]::Open("$bin\hydra-relay-linux", 'Open', 'Read', 'Read')
        try { Assert-Rejected 'Replace' } finally { $lock.Dispose() }
        Invoke-Expression $installer
        Invoke-Expression $installer
        if ((hydra --version) -ne 'hydra 0.4.0' -or (Get-Command hydra).Source -ne "$bin\hydra.exe") {
            throw 'Installed CLI was not found on PATH'
        }
        if (@($env:Path -split ';' | Where-Object { $_ -eq $bin }).Count -ne 1) { throw 'Duplicate PATH' }
        if ((Get-Content "$bin\hydra-relay-linux") -ne 'relay') { throw 'Wrong relay' }
        if ((Get-Content "$root\.hydra\config-worker.json") -ne 'keep') { throw 'Config changed' }
        Write-Output 'Windows installer tests passed'
    } finally {
        $env:Path = $originalPath
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
