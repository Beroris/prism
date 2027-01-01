# Checks that Prism takes Windows' DLLs from Windows' own folder, whatever is beside it. It runs a
# copy from a folder of its own in the temp folder, once to see which DLLs it uses and once with a
# copy of each beside it, and lists any that were taken from there. It does so for Prism in the
# tray, with Settings open, and with the overlay open.
#
# It sees only what's loaded in those seconds: not what a file dialog or opening a file brings in.
#
# It opens Prism's windows for some seconds each and ends them again, so run it on the desktop of a
# test PC where Prism isn't running.
#
#   pwsh scripts/test-dlls-windows.ps1                 # target\release\prism.exe
#   pwsh scripts/test-dlls-windows.ps1 path\to\prism.exe

param([string]$Exe = (Join-Path $PSScriptRoot '..\target\release\prism.exe'), [int]$Seconds = 6)

$ErrorActionPreference = 'Stop'
if (Get-Process | Where-Object { $_.ProcessName -like 'prism*' }) { throw 'Prism is running. Quit it first.' }
$source = (Resolve-Path $Exe).Path
$folder = Join-Path ([IO.Path]::GetTempPath()) "prism-dll-test-$PID"
$system = [Environment]::SystemDirectory
# Used now and then, so a short run may not show them.
$more = 'crypt32', 'cryptbase', 'cryptsp', 'dnsapi', 'edputil', 'iertutil', 'iphlpapi', 'netutils', 'profapi', 'propsys', 'rsaenh', 'uiautomationcore', 'urlmon', 'userenv', 'version', 'winhttp', 'winmm', 'wintrust', 'wldp'

# Runs Prism with copies of `$names` beside it. Gives the paths of the DLLs it had loaded.
function Modules([string[]]$arguments, [string[]]$names) {
    if (Test-Path $folder) { Remove-Item $folder -Recurse -Force }
    New-Item -ItemType Directory $folder | Out-Null
    # A name that ends in Portable.exe keeps its settings beside itself, in here.
    $program = Join-Path $folder 'Prism-dll-test-Portable.exe'
    Copy-Item $source $program
    $data = Join-Path $folder 'Prism settings'
    New-Item -ItemType Directory $data | Out-Null
    Set-Content (Join-Path $data 'settings.json') '{"onboarded":true,"printscreen_prompted":true,"check_updates":false}'
    foreach ($name in $names) {
        $dll = Join-Path $system $name
        if (Test-Path $dll) { Copy-Item $dll $folder }
    }
    $process = Start-Process $program -ArgumentList $arguments -WorkingDirectory $system -PassThru
    $null = $process.Handle
    if ($process.WaitForExit($Seconds * 1000)) { throw ('Prism ended by itself with 0x{0:X}.' -f $process.ExitCode) }
    $process.Refresh()
    $paths = $process.Modules | ForEach-Object FileName
    $process.Kill()
    $null = $process.WaitForExit(5000)
    $paths
}

$fails = 0
try {
    foreach ($kind in '--background', '--settings', '--region') {
        $used = Modules @($kind) @() | Where-Object { $_ -like '*.dll' } | Split-Path -Leaf
        $names = @($used) + @($more | ForEach-Object { "$_.dll" }) | Sort-Object -Unique
        $beside = @(Modules @($kind) $names | Where-Object { $_ -like "*\$(Split-Path $folder -Leaf)\*.dll" } | Split-Path -Leaf)
        if ($beside) { "  FAIL $kind took $($beside -join ', ') from its own folder"; $fails++ } else { "  ok   $kind took none of $($names.Count) from its own folder" }
    }
} finally {
    Start-Sleep 1
    Remove-Item $folder -Recurse -Force -ErrorAction SilentlyContinue
}
if ($fails) { exit 1 }
