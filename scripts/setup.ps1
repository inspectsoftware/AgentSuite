<#
.SYNOPSIS
  Sets up AgentSuite on this computer from a clone of the code repo. Safe to run again.

.DESCRIPTION
  Installs agentsuited, agentsuite-mcp and the agentsuite CLI with cargo. Optionally adds AgentSuite to Claude
  Desktop and Claude Code, and pulls your brain from your private data repo.
  macOS and Linux: scripts/setup.sh.

.EXAMPLE
  .\scripts\setup.ps1 -ClaudeDesktop -ClaudeCode -BrainRepo https://github.com/YOU/AgentSuite-brain
#>
param(
    # Add agentsuite to Claude Desktop's claude_desktop_config.json (backed up first).
    [switch]$ClaudeDesktop,
    # Register agentsuite with Claude Code (user scope).
    [switch]$ClaudeCode,
    # Private data repo to sync the brain with: agentsuited sync --repo URL.
    [string]$BrainRepo,
    # Claude Desktop config file to edit instead of the usual ones (for testing).
    [string]$ConfigPath
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$summary = New-Object System.Collections.Generic.List[string]

function Stop-Setup([string]$What, [string]$Fix) {
    Write-Host "setup: $What" -ForegroundColor Red
    Write-Host "fix: $Fix"
    exit 1
}

# Runs a native command; its exit code, not its stderr, says whether it worked.
function Invoke-Native([string]$Exe, [string[]]$Arguments, [string]$Fix) {
    $ErrorActionPreference = 'Continue'
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) {
        Stop-Setup "$Exe $($Arguments -join ' ') failed (exit $LASTEXITCODE)" $Fix
    }
}

# Exit code of a native command run without output.
function Test-Native([string]$Exe, [string[]]$Arguments) {
    $ErrorActionPreference = 'Continue'
    & $Exe @Arguments *> $null
    return $LASTEXITCODE
}

# Adds mcpServers.agentsuite to a Claude Desktop config, keeping everything else in it.
# Returns a line for the summary.
function Add-ClaudeDesktop([string]$File, [string]$Command) {
    $config = New-Object PSObject
    if (Test-Path $File) {
        $text = [System.IO.File]::ReadAllText($File)
        if ($text.Trim()) {
            try { $config = $text | ConvertFrom-Json }
            catch { Stop-Setup "$File is not valid JSON: $_" "fix the file (or move it away), then run this script again" }
        }
    }
    if (-not $config.PSObject.Properties['mcpServers']) {
        $config | Add-Member -NotePropertyName mcpServers -NotePropertyValue (New-Object PSObject)
    }
    $current = $config.mcpServers.PSObject.Properties['agentsuite']
    if ($current -and $current.Value.command -eq $Command) {
        return "Claude Desktop: $File already has agentsuite"
    }
    $config.mcpServers | Add-Member -NotePropertyName agentsuite -NotePropertyValue ([pscustomobject]@{ command = $Command }) -Force
    $note = ''
    if (Test-Path $File) {
        $backup = "$File.bak-" + (Get-Date -Format 'yyyyMMdd-HHmmss')
        Copy-Item -LiteralPath $File -Destination $backup
        $note = " (backup: $backup)"
    } else {
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $File) | Out-Null
    }
    # Without a byte-order mark, which Claude Desktop cannot parse (Set-Content -Encoding UTF8 adds one).
    [System.IO.File]::WriteAllText($File, ($config | ConvertTo-Json -Depth 32), (New-Object System.Text.UTF8Encoding $false))
    return "Claude Desktop: added agentsuite to $File$note"
}

# Rust
$cargoHome = Join-Path $env:USERPROFILE '.cargo'
if ($env:CARGO_HOME) { $cargoHome = $env:CARGO_HOME }
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    # rustup just installed it, but this terminal's PATH is older than that.
    if (Test-Path (Join-Path $cargoHome 'bin\cargo.exe')) { $env:Path = (Join-Path $cargoHome 'bin') + ';' + $env:Path }
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Stop-Setup 'Rust (cargo) is not installed.' 'install it with rustup from https://rustup.rs (or: winget install Rustlang.Rustup), plus Visual Studio Build Tools with "Desktop development with C++"; open a new terminal and run this script again.'
}
$bin = Join-Path $cargoHome 'bin'
if ($env:CARGO_INSTALL_ROOT) { $bin = Join-Path $env:CARGO_INSTALL_ROOT 'bin' }
$daemon = Join-Path $bin 'agentsuited.exe'
$shim = Join-Path $bin 'agentsuite-mcp.exe'

# Windows cannot replace a running exe. The next MCP connection starts the new daemon.
# `stop` only reaches the default home's daemon, and Phase 1 builds have no `stop`; their
# detached daemon outlives the clients, so whatever still runs from this exe is ended
# (SQLite is crash-safe, and the next start closes its sessions).
if (Test-Path $daemon) {
    $null = Test-Native $daemon @('stop')
    $exe = [System.IO.Path]::GetFullPath($daemon)
    Get-Process agentsuited -ErrorAction SilentlyContinue | Where-Object Path -eq $exe |
        Stop-Process -Force -PassThru | Wait-Process
}
foreach ($crate in 'daemon', 'shim', 'cli') {
    Invoke-Native 'cargo' @('install', '--locked', '--path', (Join-Path $root "crates\$crate")) 'read the cargo error above; if a file is in use, quit Claude Desktop, Claude Code and any other client using AgentSuite, then run this script again (it ends a leftover agentsuited)'
}
$summary.Add("installed agentsuited, agentsuite-mcp and agentsuite (the CLI) in $bin")

if ($ClaudeDesktop) {
    if ($ConfigPath) {
        $targets = @($ConfigPath)
    } else {
        $targets = @(Join-Path $env:APPDATA 'Claude\claude_desktop_config.json')
        # The Microsoft Store build of Claude Desktop reads its config from its package folder.
        $packages = Join-Path $env:LOCALAPPDATA 'Packages'
        if (Test-Path $packages) {
            foreach ($p in Get-ChildItem -LiteralPath $packages -Directory -Filter 'Claude_*') {
                $targets += Join-Path $p.FullName 'LocalCache\Roaming\Claude\claude_desktop_config.json'
            }
        }
    }
    foreach ($file in $targets) { $summary.Add((Add-ClaudeDesktop $file $shim)) }
}

if ($ClaudeCode) {
    # npm also puts an extensionless shell script named claude on PATH; Windows cannot run it.
    $claude = Get-Command claude -CommandType Application -All -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -in '.exe', '.cmd', '.bat' } | Select-Object -First 1
    if (-not $claude) {
        $summary.Add('Claude Code: skipped, claude is not on PATH (install Claude Code, then run this script again with -ClaudeCode)')
    } elseif ((Test-Native $claude.Source @('mcp', 'get', 'agentsuite')) -eq 0) {
        $summary.Add('Claude Code: agentsuite is already registered')
    } else {
        Invoke-Native $claude.Source @('mcp', 'add', '--scope', 'user', 'agentsuite', '--', 'agentsuite-mcp') 'run: claude mcp add --scope user agentsuite -- agentsuite-mcp'
        $summary.Add('Claude Code: registered agentsuite (user scope)')
    }
}

if ($BrainRepo) {
    Invoke-Native $daemon @('sync', '--repo', $BrainRepo) 'follow the fix line above, then run this script again'
    $summary.Add("brain: synced with $BrainRepo")
}

Write-Host ''
Write-Host 'AgentSuite setup:'
foreach ($line in $summary) { Write-Host "  - $line" }
if ($ClaudeDesktop) { Write-Host 'Restart Claude Desktop to load AgentSuite.' }
