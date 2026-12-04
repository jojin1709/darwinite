$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot
try {
    Write-Host "Building darwinite.exe and darwinite-gui.exe (release)..."
    cargo +stable-x86_64-pc-windows-gnu build --release -p darwinite-host -p darwinite-gui
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }

    $ReleaseDir = Join-Path $RepoRoot "target\x86_64-pc-windows-gnu\release"
    $SourceCli = Join-Path $ReleaseDir "darwinite.exe"
    $SourceGui = Join-Path $ReleaseDir "darwinite-gui.exe"

    if (-not (Test-Path $SourceCli)) { throw "Expected binary not found at $SourceCli" }
    if (-not (Test-Path $SourceGui)) { throw "Expected binary not found at $SourceGui" }

    $InstallDir = Join-Path $env:USERPROFILE ".darwinite\bin"
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    $TargetCli = Join-Path $InstallDir "darwinite.exe"
    $TargetGui = Join-Path $InstallDir "darwinite-gui.exe"
    Copy-Item -Force $SourceCli $TargetCli
    Copy-Item -Force $SourceGui $TargetGui
    Write-Host "Installed darwinite.exe     -> $TargetCli"
    Write-Host "Installed darwinite-gui.exe -> $TargetGui"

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

    # Create Start Menu & Desktop shortcuts for Darwinite GUI
    $WshShell = New-Object -ComObject WScript.Shell
    $StartMenuPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Darwinite.lnk"
    $DesktopPath = Join-Path ([Environment]::GetFolderPath("Desktop")) "Darwinite.lnk"

    foreach ($ShortcutPath in @($StartMenuPath, $DesktopPath)) {
        $Shortcut = $WshShell.CreateShortcut($ShortcutPath)
        $Shortcut.TargetPath = $TargetGui
        $Shortcut.WorkingDirectory = $InstallDir
        $Shortcut.Description = "Darwinite - WSM Host-to-Guest Control Center"
        $Shortcut.Save()
        Write-Host "Created shortcut: $ShortcutPath"
    }

    Write-Host ""
    Write-Host "Done! Launch 'Darwinite' from Start Menu/Desktop, or run: darwinite status"
}
finally {
    Pop-Location
}
