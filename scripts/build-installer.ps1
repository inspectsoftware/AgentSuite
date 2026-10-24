<#
.SYNOPSIS
  Builds the Windows installer: dist\AgentSuite-Setup-<version>.exe.

.DESCRIPTION
  Release-builds agentsuited and agentsuite-mcp, builds the desktop app (pnpm tauri build
  --no-bundle), then compiles installer\AgentSuite.iss with Inno Setup 6, which also packs the
  VC++ runtime from the Visual Studio Build Tools. Prints the installer's path, size and SHA-256.
  Needs Rust (with the Build Tools' C++ workload), Node.js and Inno Setup 6
  (https://jrsoftware.org/isdl.php); pnpm is fetched with npx when it is not installed.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
#>

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$app = Join-Path $root 'apps\desktop'
$started = Get-Date

function Stop-Build([string]$What, [string]$Fix) {
    Write-Host "build-installer: $What" -ForegroundColor Red
    Write-Host "fix: $Fix"
    exit 1
}

# Runs a native command; its exit code, not its stderr, says whether it worked.
function Invoke-Native([string]$Exe, [string[]]$Arguments, [string]$Fix) {
    $ErrorActionPreference = 'Continue'
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) {
        Stop-Build "$Exe $($Arguments -join ' ') failed (exit $LASTEXITCODE)" $Fix
    }
}

# Where cargo puts this manifest's builds (CARGO_TARGET_DIR may move it).
function Get-ReleaseDir([string]$Manifest) {
    $meta = & cargo metadata --no-deps --format-version 1 --manifest-path $Manifest | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { Stop-Build "cargo metadata failed for $Manifest" 'run it yourself to see why' }
    return Join-Path $meta.target_directory 'release'
}

# The workspace version; the app must ship with the same one.
$version = [regex]::Match((Get-Content -Raw "$root\Cargo.toml"), '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"').Groups[1].Value
$appVersion = [regex]::Match((Get-Content -Raw "$app\src-tauri\Cargo.toml"), '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
$confVersion = (Get-Content -Raw "$app\src-tauri\tauri.conf.json" | ConvertFrom-Json).version
if (-not $version) { Stop-Build 'Cargo.toml has no [workspace.package] version' 'add version = "x.y.z" under [workspace.package]' }
if ($appVersion -ne $version -or $confVersion -ne $version) {
    Stop-Build "versions differ: Cargo.toml $version, apps\desktop\src-tauri\Cargo.toml $appVersion, tauri.conf.json $confVersion" 'set all three to the same version'
}

# Inno Setup first, so a missing compiler fails before the long builds.
$iscc = @(
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { Stop-Build 'Inno Setup 6 (ISCC.exe) was not found' 'install it from https://jrsoftware.org/isdl.php (or: winget install JRSoftware.InnoSetup), then run this again' }

# The VC++ runtime DLLs agentsuited and agentsuite-mcp import; Setup ships them next to the exes.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = if (Test-Path $vswhere) { & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath }
$redist = if ($vs) { Get-Content "$vs\VC\Auxiliary\Build\Microsoft.VCRedistVersion.default.txt" -TotalCount 1 -ErrorAction SilentlyContinue }
$crt = if ($redist) { Convert-Path "$vs\VC\Redist\MSVC\$($redist.Trim())\x64\Microsoft.VC14*.CRT" -ErrorAction SilentlyContinue | Select-Object -First 1 }
if (-not $crt) {
    Stop-Build 'the Visual C++ runtime (VC\Redist\MSVC\<version>\x64\Microsoft.VC14x.CRT) was not found' 'add "Desktop development with C++" to the Visual Studio Build Tools (Rust needs it too), then run this again'
}

Write-Host "Building agentsuited, agentsuite-mcp and agentsuite $version (release)"
Invoke-Native cargo @('build', '--release', '--locked', '--manifest-path', "$root\Cargo.toml", '-p', 'agentsuite-daemon', '-p', 'agentsuite-shim', '-p', 'agentsuite-cli') 'fix the build error above, then run this again'

Write-Host 'Building the desktop app (release)'
$pnpm, $pnpmArgs = 'pnpm', @()
if (-not (Get-Command pnpm -ErrorAction SilentlyContinue)) { $pnpm, $pnpmArgs = 'npx', @('--yes', 'pnpm@9') }
Push-Location $app
try {
    # Every time: pnpm runs scripts on stale node_modules without a word; a no-op when they match.
    Invoke-Native $pnpm ($pnpmArgs + @('install', '--frozen-lockfile')) 'check your network connection; if pnpm says the lockfile is outdated, run pnpm install in apps\desktop. Then run this again'
    Invoke-Native $pnpm ($pnpmArgs + @('tauri', 'build', '--no-bundle', '--', '--locked')) 'fix the build error above, then run this again'
} finally {
    Pop-Location
}

Write-Host 'Compiling the installer'
$bin = Get-ReleaseDir "$root\Cargo.toml"
$appBin = Get-ReleaseDir "$app\src-tauri\Cargo.toml"
Invoke-Native $iscc @('/Q', "/DAppVersion=$version", "/DBin=$bin", "/DAppBin=$appBin", "/DCrt=$crt", "$root\installer\AgentSuite.iss") 'fix the error ISCC names above, then run this again'

$setup = Get-Item "$root\dist\AgentSuite-Setup-$version.exe"
$hash = (Get-FileHash -Algorithm SHA256 $setup.FullName).Hash.ToLower()
Write-Host ''
Write-Host "Installer: $($setup.FullName)" -ForegroundColor Green
Write-Host ("Size:      {0:N1} MB" -f ($setup.Length / 1MB))
Write-Host "SHA-256:   $hash"
Write-Host ("Built in   {0:N0} s" -f ((Get-Date) - $started).TotalSeconds)
