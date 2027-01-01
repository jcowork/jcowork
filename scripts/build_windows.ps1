# Windows PowerShell 5.1 or PowerShell 7, x64 Windows.
[CmdletBinding()]
param([switch]$BuildOnly)
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Run this script on Windows.' }

function Install-BuildPackage {
    param([string]$Id, [string]$Override)
    if (!(Get-Command winget.exe -ErrorAction SilentlyContinue)) {
        throw "Install Microsoft App Installer (winget) and rerun to install $Id."
    }
    $options = @('install', '--id', $Id, '--exact', '--source', 'winget', '--silent')
    if ($Override) { $options += @('--override', $Override) }
    & winget.exe @options
    if ($LASTEXITCODE -ne 0) { throw "winget failed for $Id ($LASTEXITCODE). Check for pending restarts." }
    $env:Path = [Environment]::GetEnvironmentVariable('Path','Machine') + ';' +
                [Environment]::GetEnvironmentVariable('Path','User') + ';' + $env:Path
}

function Test-BuildTools {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (!(Test-Path $vswhere)) { return $false }
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    $sdk = Test-Path "${env:ProgramFiles(x86)}\Windows Kits\10\Lib\*\um\x64\kernel32.lib"
    return ($vs -and $sdk)
}

function Test-WebView {
    foreach ($base in @($env:LOCALAPPDATA, ${env:ProgramFiles(x86)}, $env:ProgramFiles)) {
        if (Test-Path "$base\Microsoft\EdgeWebView\Application\*\msedgewebview2.exe") { return $true }
    }
    return $false
}

function Test-Node {
    if (!(Get-Command node.exe -ErrorAction SilentlyContinue) -or
        !(Get-Command npm.cmd -ErrorAction SilentlyContinue)) { return $false }
    & node.exe -e "process.exit(Number(process.versions.node.split('.')[0]) >= 24 ? 0 : 1)"
    return ($LASTEXITCODE -eq 0)
}

Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (!(Test-BuildTools)) {
        Install-BuildPackage 'Microsoft.VisualStudio.2022.BuildTools' '--wait --quiet --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
        if (!(Test-BuildTools)) { throw 'Add Desktop development with C++ and Windows SDK in Visual Studio Installer, then rerun.' }
    }
    if (!(Test-Node)) { Install-BuildPackage 'OpenJS.NodeJS.LTS' }
    if (!(Test-Node)) { throw 'Node.js 24+ and npm must be on PATH.' }
    if (!(Get-Command rustup.exe -ErrorAction SilentlyContinue)) { Install-BuildPackage 'Rustlang.Rustup' }
    $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
    if (!(& rustup.exe toolchain list | Select-String '^stable-x86_64-pc-windows-msvc')) {
        & rustup.exe toolchain install $env:RUSTUP_TOOLCHAIN --profile minimal
        if ($LASTEXITCODE) { throw 'Rust MSVC installation failed.' }
    }
    & cargo.exe --version
    if ($LASTEXITCODE) { throw 'Cargo is not ready.' }
    # WebView2 is only needed when the desktop window opens.
    $webViewSetup = $null
    if (!$BuildOnly -and !(Test-WebView)) {
        $webViewSetup = Start-Process -FilePath winget.exe -ArgumentList @(
            'install', '--id', 'Microsoft.EdgeWebView2Runtime', '--exact', '--source', 'winget', '--silent'
        ) -PassThru
    }
    & node.exe scripts/build_desktop.mjs
    if ($LASTEXITCODE) { throw 'Desktop build failed.' }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    Write-Host "Installers: $target\release\bundle\msi and $target\release\bundle\nsis"
    if (!$BuildOnly) {
        if ($webViewSetup) { $webViewSetup.WaitForExit() }
        if (!(Test-WebView)) { throw 'WebView2 runtime was not detected after installation.' }
        if (Get-NetTCPConnection -State Listen -LocalPort 3000 -ErrorAction SilentlyContinue) {
            throw 'Build complete. Close the app using port 3000 before launching Jcowork.'
        }
        Start-Process -FilePath "$target\release\jcowork-desktop.exe" -WorkingDirectory $PWD.Path
    }
} finally {
    Pop-Location
}
