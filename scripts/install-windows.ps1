# Install Prism for the current user: no admin rights needed.
#
#   pwsh scripts/install-windows.ps1              # build (if needed), install, add to Start menu, start it
#   pwsh scripts/install-windows.ps1 -Uninstall   # remove it again (your settings stay unless -Purge)
#
# Installs to %LOCALAPPDATA%\Programs\Prism and adds a Start menu shortcut.
param([switch]$Uninstall, [switch]$Purge, [switch]$NoStart)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$name = 'Prism'
$dir = Join-Path $env:LOCALAPPDATA "Programs\$name"
$exe = Join-Path $dir 'prism.exe'
$lnk = Join-Path ([Environment]::GetFolderPath('Programs')) "$name.lnk"

function Stop-Running {
    if (Test-Path $exe) {
        & $exe --quit 2>$null
        Start-Sleep -Milliseconds 500
    }
    Get-Process prism -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } | Stop-Process -Force
}

if ($Uninstall) {
    Stop-Running
    # Give Print Screen and the Win+S keys (Win+Shift+S among them) back if this app had taken
    # them. Prism puts them back as they were before it took them, and says how that went:
    # 0 they're back (or were never taken), 1 it tried and Windows refused, 2 it can't read its
    # settings. Builds from before it could all call themselves 0.1.0, and would start up
    # instead: for those, and when Prism doesn't know, the keys go back to how Windows comes.
    # Where it tried and was refused, what it managed is left alone rather than written over.
    $restored = -1
    if ((Test-Path $exe) -and ((Get-Item $exe).VersionInfo.FileVersion -ne '0.1.0')) {
        $asked = Start-Process $exe '--restore-keys' -PassThru -WindowStyle Hidden
        # Held from the start, or the exit code can't be read once it has finished.
        $null = $asked.Handle
        if ($asked.WaitForExit(15000)) { $restored = $asked.ExitCode } else { $asked.Kill() }
    }
    $settings = Join-Path $env:APPDATA "$name\settings.json"
    # Read as text rather than as JSON: the settings file may be the thing that's broken, and
    # even then it can show which keys Prism holds, and how Windows was set. With no such note,
    # the switches say. Files from before version 1.4 have one switch for both.
    $text = if (Test-Path $settings) { (Get-Content $settings -Raw) -replace '\s', '' } else { '' }
    function Test-Took($switch, $held) {
        if ($text -match "`"$held`":") { $text -match "`"$held`":true" } else { $text -match "`"($switch|replace_snipping)`":true" }
    }
    $unknown = $restored -notin 0, 1
    if ($unknown -and (Test-Took 'take_print_screen' 'print_screen_held')) {
        $keyboard = 'HKCU:\Control Panel\Keyboard'
        if ($text -match '"print_screen":null') { Remove-ItemProperty $keyboard PrintScreenKeyForSnippingEnabled -ErrorAction SilentlyContinue }
        else { Set-ItemProperty $keyboard PrintScreenKeyForSnippingEnabled $(if ($text -match '"print_screen":0') { 0 } else { 1 }) -Type DWord }
    }
    if ($unknown -and (Test-Took 'take_win_shift_s' 'win_s_held') -and $text -notmatch '"win_s_off":true') {
        $advanced = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced'
        $letters = (Get-ItemProperty $advanced -Name DisabledHotkeys -ErrorAction SilentlyContinue).DisabledHotkeys
        if ($null -ne $letters) {
            $letters = $letters -replace '[Ss]', ''
            if ($letters) { Set-ItemProperty $advanced DisabledHotkeys $letters -Type String }
            else { Remove-ItemProperty $advanced DisabledHotkeys }
        }
    }
    Remove-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' $name -ErrorAction SilentlyContinue
    Remove-Item $lnk, $dir -Recurse -Force -ErrorAction SilentlyContinue
    # When Windows refused, the settings hold the only note of how it was, so they stay.
    if ($restored -eq 1) { Write-Host "Windows wouldn't let its shortcut settings be put back. Prism's settings were kept, as they say how Windows was set: $settings" }
    elseif ($Purge) { Remove-Item (Join-Path $env:APPDATA $name) -Recurse -Force -ErrorAction SilentlyContinue }
    Write-Host "Removed $name."
    return
}

$built = Join-Path $root 'target\release\prism.exe'
if (-not (Test-Path $built)) {
    cargo build --release -p prism-windows --manifest-path (Join-Path $root 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw 'build failed' }
}

Stop-Running
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item $built $exe -Force

$shell = New-Object -ComObject WScript.Shell
$s = $shell.CreateShortcut($lnk)
$s.TargetPath = $exe
$s.WorkingDirectory = $dir
$s.Description = 'Screenshot and annotate'
$s.Save()

Write-Host "Installed to $dir"
Write-Host "Start menu: $name"
# First start: the tray icon plus a short welcome card. Later starts open a capture.
if (-not $NoStart) { Start-Process $exe }
