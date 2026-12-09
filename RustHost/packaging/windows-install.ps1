<#
.SYNOPSIS
Installs Sill for this Windows user: builds it, puts Sill.exe in the Start menu, starts it at
login, and opens it. No administrator rights.

.DESCRIPTION
Until Sill has a proper installer (docs/windows-host-plan.md, W6), this is how to have it as an
app rather than a terminal:

  - builds RustHost (release, with Send Audio) unless -NoBuild;
  - copies Sill.exe (the app, no terminal) and sill-windows.exe (the commands) to
    %LOCALAPPDATA%\Programs\Sill, stopping the Sill running from there first;
  - adds Sill to the Start menu;
  - turns on Launch at Login (the tray menu's switch: the Run key, pointing at Sill.exe);
  - opens Sill.

Run it again after pulling changes to update. Pairings and settings stay in %APPDATA%\Sill;
the app's log is %LOCALAPPDATA%\Sill\Sill.log. GStreamer must be installed and on PATH
(docs/windows-setup.md).

.EXAMPLE
powershell -ExecutionPolicy Bypass -File RustHost\packaging\windows-install.ps1

.EXAMPLE
powershell -ExecutionPolicy Bypass -File RustHost\packaging\windows-install.ps1 -Uninstall
#>
param(
    # Use what is already built in RustHost\target\release.
    [switch]$NoBuild,
    # Build without Send Audio (no FDK AAC).
    [switch]$NoSound,
    # Stop Sill, and take it out of the Start menu and login. Pairings stay.
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot           # RustHost
$dir = Join-Path $env:LOCALAPPDATA 'Programs\Sill'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Sill.lnk'

function Stop-InstalledSill {
    # Only the copy installed here; a host run from a terminal is the user's to stop.
    Get-Process -Name 'Sill', 'sill-windows' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) } |
        ForEach-Object { Stop-Process -Id $_.Id -Force; $_.WaitForExit(5000) | Out-Null }
}

if ($Uninstall) {
    if (Test-Path "$dir\sill-windows.exe") { & "$dir\sill-windows.exe" login off | Out-Null }
    Stop-InstalledSill
    Remove-Item -Force -ErrorAction SilentlyContinue $shortcut
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $dir
    Write-Host "Sill is uninstalled. Pairings and settings are kept in $env:APPDATA\Sill."
    return
}

if (-not $NoBuild) {
    if (-not $env:PKG_CONFIG_PATH -and $env:GSTREAMER_1_0_ROOT_MSVC_X86_64) {
        $env:PKG_CONFIG_PATH = Join-Path $env:GSTREAMER_1_0_ROOT_MSVC_X86_64 'lib\pkgconfig'
    }
    $features = if ($NoSound) { @() } else { @('--features', 'sound') }
    Push-Location $root
    # cargo reports progress on stderr, which Windows PowerShell would take as an error.
    $ErrorActionPreference = 'Continue'
    try {
        & cargo build --release -p sill-windows @features
        if ($LASTEXITCODE -ne 0) { throw "the build failed (cargo exited $LASTEXITCODE)" }
    } finally {
        $ErrorActionPreference = 'Stop'
        Pop-Location
    }
}

$built = Join-Path $root 'target\release'
foreach ($exe in 'Sill.exe', 'sill-windows.exe') {
    if (-not (Test-Path (Join-Path $built $exe))) { throw "$exe is not built in $built" }
}

Stop-InstalledSill
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item -Force (Join-Path $built 'Sill.exe'), (Join-Path $built 'sill-windows.exe') $dir

$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($shortcut)
$link.TargetPath = "$dir\Sill.exe"
$link.WorkingDirectory = $dir
$link.Description = 'Stream this PC''s windows to Sill on iPhone and iPad'
$link.Save()

# Launch at Login: sill-windows.exe registers Sill.exe beside it.
& "$dir\sill-windows.exe" login on | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'turning on Launch at Login failed' }

Start-Process "$dir\Sill.exe"
Write-Host "Sill is installed in $dir, in the Start menu, starts at login, and is running."
Write-Host 'Its icon is in the notification area, by the clock.'
