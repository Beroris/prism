# Build a release in dist/:
#
#   pwsh scripts/package-windows.ps1
#
#   dist/Prism-<version>-Setup.exe     the installer, which most people want
#   dist/Prism-<version>-Portable.exe  runs from anywhere and keeps its settings beside itself
#
# The installer needs Inno Setup 6: winget install JRSoftware.InnoSetup
#
# To sign the exe, the installer and the uninstaller inside it, say which certificate to use,
# as a parameter or in the environment. docs/SIGNING.md has the details.
#
#   -SignThumbprint  PRISM_SIGN_THUMBPRINT  a certificate in the Windows certificate store, by
#                                           its SHA-1 thumbprint
#   -SignArgs        PRISM_SIGN_ARGS        signtool arguments that pick the certificate some
#                                           other way, for a signing service
#   -TimestampUrl    PRISM_TIMESTAMP_URL    the timestamp server. "none" leaves the timestamp
#                                           off, which is only for testing
#
# With neither of the first two, nothing is signed, and the script says so.
param(
    [string]$SignThumbprint = $env:PRISM_SIGN_THUMBPRINT,
    [string]$SignArgs = $env:PRISM_SIGN_ARGS,
    [string]$TimestampUrl = $env:PRISM_TIMESTAMP_URL
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
if (-not $TimestampUrl) { $TimestampUrl = "http://timestamp.digicert.com" }

# signtool.exe comes with the Windows SDK. The newest one installed is used.
function Find-SignTool {
    $onPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    $newest = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
    if (-not $newest) { throw "signtool.exe isn't installed. It comes with the Windows SDK: winget install Microsoft.WindowsSDK.10.0.26100" }
    $newest.FullName
}

Push-Location $root
try {
    cargo build --release --locked -p prism-windows
    if ($LASTEXITCODE -ne 0) { throw "build failed" }
    $version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    $dist = Join-Path $root "dist"
    Remove-Item $dist -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $dist | Out-Null

    # The exe that ships is a copy, so signing it leaves the build's own alone.
    $stage = Join-Path $root "target\package"
    New-Item -ItemType Directory -Force $stage | Out-Null
    $exe = Join-Path $stage "prism.exe"
    Copy-Item target\release\prism.exe $exe -Force

    $signing = [bool]($SignThumbprint -or $SignArgs)
    if ($signing) {
        $signtool = Find-SignTool
        # SHA-256 throughout, and the name and link Windows shows when it asks about the file.
        $how = "sign /fd SHA256 /d Prism /du https://github.com/Beroris/prism"
        if ($TimestampUrl -ne "none") { $how += " /tr $TimestampUrl /td SHA256" }
        if ($SignThumbprint) { $how += " /sha1 $($SignThumbprint -replace '[^0-9A-Fa-f]', '')" }
        if ($SignArgs) { $how += " $SignArgs" }
        $signed = Start-Process $signtool -ArgumentList "$how `"$exe`"" -Wait -NoNewWindow -PassThru
        if ($signed.ExitCode -ne 0) { throw "signing prism.exe failed" }
    }

    # Portable: the same exe. "Portable" in its name is what makes it keep settings beside itself.
    $portable = Join-Path $dist "Prism-$version-Portable.exe"
    Copy-Item $exe $portable

    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw "Inno Setup 6 isn't installed: winget install JRSoftware.InnoSetup" }
    $options = @("/Q", "/DAppVersion=$version", "/DSourceExe=$exe")
    if ($signing) {
        # Inno Setup signs the uninstaller it makes and then the installer, with the same command.
        # In its own notation, $q is a quote mark and $f the file.
        $options += @("/DSign", ('/Sprism=$q' + $signtool + '$q ' + ($how -replace '"', '$q') + ' $f'))
    }
    & $iscc @options installer\prism.iss
    if ($LASTEXITCODE -ne 0) { throw "installer build failed" }
    $setup = Join-Path $dist "Prism-$version-Setup.exe"

    if ($signing) {
        # A release never goes out with a signature Windows won't accept, or signed in two names.
        $signers = foreach ($file in $setup, $portable) {
            $signature = Get-AuthenticodeSignature $file
            if ($signature.Status -ne "Valid") { throw "$(Split-Path $file -Leaf) isn't validly signed: $($signature.StatusMessage)" }
            if ($TimestampUrl -ne "none" -and -not $signature.TimeStamperCertificate) { throw "$(Split-Path $file -Leaf) has no timestamp" }
            $signature.SignerCertificate.Subject
        }
        if (@($signers | Select-Object -Unique).Count -ne 1) { throw "the installer and the exe are signed in different names" }
        Write-Host "signed by $($signers[0])"
    } else {
        Write-Host "not signed: no certificate was given (see docs/SIGNING.md)"
    }
    Write-Host "wrote $setup"
    Write-Host "wrote $portable"
} finally { Pop-Location }
