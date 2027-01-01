# Install Hydra and its Linux job relay for this user. Keep variables local
# when the script is piped to Invoke-Expression in a PowerShell session.
& {
    $ErrorActionPreference = 'Stop'
    $version = '0.4.2'
    $manifestSha256 = '4bdd63be6d3628f85c1ab8f465de054a32f4b27dd6b54a7520e7fa374ea69abf'
    $base = "https://github.com/minusxai/hydra/releases/download/v$version"
    $arch = $env:PROCESSOR_ARCHITEW6432
    if (!$arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
    if ($env:OS -ne 'Windows_NT' -or $arch -ne 'AMD64') {
        throw 'This installer requires Windows x64.'
    }
    $bin = Join-Path $HOME '.hydra\bin'
    $tar = Join-Path $env:SystemRoot 'System32\tar.exe'
    $stage = Join-Path $bin ('.install.' + [Guid]::NewGuid().ToString('N'))

    function Get-HydraFile($name) {
        $path = Join-Path $stage $name
        & curl.exe -fsSL --connect-timeout 15 --retry 3 --proto '=https' --proto-redir '=https' --tlsv1.2 -o $path "$base/$name"
        if ($LASTEXITCODE -ne 0) { throw "Failed to download $name" }
        return $path
    }

    function Assert-HydraHash($path, $expected, $name) {
        if (!$expected -or (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $expected) {
            throw "Checksum mismatch for $name"
        }
    }

    function Expand-HydraFile($target, $member) {
        $name = "hydra-v$version-$target"
        $pattern = '^([0-9a-f]{64})  ' + [regex]::Escape($name) + '$'
        $lines = @($checksums -match $pattern)
        if ($lines.Count -ne 1) { throw "Missing or invalid checksum entry for $name" }
        $path = Get-HydraFile $name
        Assert-HydraHash $path $lines[0].Substring(0,64) $name
        & $tar -xf $path -C $stage $member
        if ($LASTEXITCODE -ne 0) { throw "Failed to extract $member from $name" }
        $file = Get-Item -LiteralPath (Join-Path $stage $member)
        if (!$file.Length -or $file.LinkType) { throw "Invalid executable in $name" }
    }

    New-Item -ItemType Directory -Path $stage -Force | Out-Null
    $cleanup = $true
    try {
        $checksumPath = Get-HydraFile 'SHA256SUMS.txt'
        Assert-HydraHash $checksumPath $manifestSha256 'SHA256SUMS.txt'
        $checksums = @(Get-Content -LiteralPath $checksumPath)
        Expand-HydraFile 'win32-x64.zip' 'hydra.exe'
        Expand-HydraFile 'linux-x64.tar.gz' 'hydra'
        Rename-Item -LiteralPath "$stage\hydra" -NewName 'hydra-relay-linux'
        $actual = & "$stage\hydra.exe" --version
        if ($LASTEXITCODE -ne 0 -or "$actual" -cne "hydra $version") {
            throw 'Unexpected hydra version or executable failed to start.'
        }

        # Windows allows renaming a running executable, but cannot remove
        # its backup. Check for a live image before changing either file.
        if ([IO.File]::Exists("$bin\hydra.exe")) {
            try {
                [IO.File]::Open("$bin\hydra.exe", 'Open', 'ReadWrite', 'None').Dispose()
            } catch {
                throw 'Hydra is in use or cannot be updated. Stop the hub and worker before reinstalling.'
            }
        }

        # Save the previous pair until both moves succeed.
        $updated = @()
        try {
            foreach ($name in 'hydra.exe', 'hydra-relay-linux') {
                $dest = Join-Path $bin $name
                if ([IO.File]::Exists($dest)) {
                    [IO.File]::Replace("$stage\$name", $dest, "$stage\$name.old")
                } else {
                    [IO.File]::Move("$stage\$name", $dest)
                }
                $updated += $name
            }
        } catch {
            $cleanup = $false
            foreach ($name in $updated) {
                if ([IO.File]::Exists("$stage\$name.old")) {
                    [IO.File]::Replace("$stage\$name.old", "$bin\$name", "$stage\$name.failed")
                } else {
                    [IO.File]::Delete("$bin\$name")
                }
            }
            $cleanup = $true
            throw
        }
        $env:Path = (@($bin) + @($env:Path -split ';' | Where-Object { $_ -ne $bin })) -join ';'
        Write-Output "Installed $actual in $bin and added it to PATH for this session."
    } finally {
        if ($cleanup) { Remove-Item -LiteralPath $stage -Recurse -Force }
        else { Write-Warning "Rollback failed. Recover the previous binaries from $stage." }
    }
}
