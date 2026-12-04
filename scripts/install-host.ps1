$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot
try {
    Write-Host "Building darwinite.exe (release)..."
    cargo +stable-x86_64-pc-windows-gnu build --release -p darwinite-host
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }

    $SourceExe = Join-Path $RepoRoot "target\x86_64-pc-windows-gnu\release\darwinite.exe"
    if (-not (Test-Path $SourceExe)) {
        throw "Expected binary not found at $SourceExe"
    }

    $InstallDir = Join-Path $env:USERPROFILE ".darwinite\bin"
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    $TargetExe = Join-Path $InstallDir "darwinite.exe"
    Copy-Item -Force $SourceExe $TargetExe
    Write-Host "Installed darwinite.exe to $TargetExe"

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $PathEntries = @()
    if (-not [string]::IsNullOrWhiteSpace($UserPath)) {
        $PathEntries = $UserPath -split ";" | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    }

    $NormalizedInstallDir = $InstallDir.TrimEnd("\").ToLowerInvariant()
    $AlreadyInPath = $PathEntries | Where-Object { $_.TrimEnd("\").ToLowerInvariant() -eq $NormalizedInstallDir }

    if (-not $AlreadyInPath) {
        $NewUserPath = (@($PathEntries) + $InstallDir) -join ";"
        [Environment]::SetEnvironmentVariable("Path", $NewUserPath, "User")
        $env:Path = "$env:Path;$InstallDir"
        Write-Host "Added $InstallDir to Windows User PATH."
    } else {
        Write-Host "$InstallDir is already in Windows User PATH."
    }

    Write-Host ""
    Write-Host "Done! Open a new terminal and run: darwinite status"
}
finally {
    Pop-Location
}
