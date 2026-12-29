# Build Snippets, put the exe in bin\, and make Windows keep it running.
#
# From a release zip (snippets.exe beside this script, no Cargo.toml) nothing is built: that
# snippets.exe is the one installed. Unzip it where it can stay first: bin\ is made beside it.
#
#   powershell -ExecutionPolicy Bypass -File install.ps1
#   powershell -ExecutionPolicy Bypass -File install.ps1 -Config <file>
#   powershell -ExecutionPolicy Bypass -File install.ps1 -Uninstall
#   powershell -ExecutionPolicy Bypass -File install.ps1 -DryRun     # say which settings file, change nothing
#
# Without -Config an update keeps the settings file the installed Snippets already uses (the
# Snippets task's --config). Only a first install, or a task without --config, uses the
# standard file, %APPDATA%\Snippets\snippets.json, written with three examples the first time.
#
# "Keep it running" is a scheduled task named Snippets that fires every minute and does
# nothing when Snippets is already up: after a power-on it is back within a minute of
# signing in, and if it ever crashes it comes back by itself. No administrator rights needed.
param(
    [string]$Config = '',
    [switch]$Uninstall,
    [switch]$NoBuild,
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$exe = Join-Path $root 'bin\snippets.exe'
if (Test-Path (Join-Path $root 'Cargo.toml')) {
    $src = Join-Path $root 'target\release\snippets.exe'
} else {
    $src = Join-Path $root 'snippets.exe' # a release zip: the program is beside this script
    $NoBuild = $true
}
$task = 'Snippets'

function Stop-Snippets {
    # Disabled first, or the every-minute trigger could start it again under our feet.
    cmd /c "schtasks /Change /TN $task /DISABLE >nul 2>&1"
    cmd /c "schtasks /End /TN $task >nul 2>&1"
    for ($i = 0; $i -lt 40; $i++) {
        $p = Get-Process snippets -ErrorAction SilentlyContinue
        if (-not $p) { break }
        $p | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 150
    }
}

# The settings file the Snippets task already passes with --config: $null when there is no
# task (a first install), '' when the task has no --config (the standard file).
function Read-TaskConfig([string]$xml) {
    if (-not $xml) { return $null }
    $doc = [xml]$xml
    $a = $doc.Task.Actions.Exec.Arguments
    if ($a -match '--config\s+"([^"]+)"') { return $Matches[1] }
    if ($a -match '--config\s+(\S+)') { return $Matches[1] }
    return ''
}
function Get-TaskXml {
    $out = cmd /c "schtasks /Query /TN $task /XML 2>nul"
    if ($LASTEXITCODE -ne 0) { return '' }
    return ($out -join "`n")
}

if ($Uninstall) {
    Stop-Snippets
    cmd /c "schtasks /Delete /TN $task /F >nul 2>&1"
    Write-Host 'Snippets is stopped and will no longer start by itself.'
    exit 0
}

# Which settings file: the one given, else the one the task already uses, else the standard
# one (the first --check writes it). Decided before anything is stopped or built.
$cfgFile = Join-Path $env:APPDATA 'Snippets\snippets.json'
if ($Config) {
    $Config = [IO.Path]::GetFullPath($Config)
    $why = 'given with -Config'
} else {
    $kept = Read-TaskConfig (Get-TaskXml)
    if ($kept) {
        $Config = $kept
        $why = 'kept from the installed Snippets task'
    } elseif ($null -eq $kept) {
        $why = 'first install: the standard file'
    } else {
        $why = 'the installed task uses the standard file'
    }
}
if ($Config) { $cfgFile = $Config }
Write-Host "Settings file: $cfgFile ($why)"
Write-Host "Program: $(if ($NoBuild) { $src } else { 'built from source' }), installed as $exe"
if ($DryRun) { exit 0 }

if (-not $NoBuild) {
    Push-Location $root
    cargo build --release
    if ($LASTEXITCODE -ne 0) { Pop-Location; throw 'build failed' }
    Pop-Location
}
if (-not (Test-Path $src)) { throw "$src is missing: build it first (cargo build --release)" }

$cfgArgs = @()
if ($Config) { $cfgArgs = @('--config', $Config) }

# The settings file must be valid before anything is stopped: a stop also disables the
# task, and a Snippets that was running would not come back. A downloaded zip marks its
# files as coming from the internet: Windows could refuse to run the program.
Unblock-File $src -ErrorAction SilentlyContinue
$check = & $src @cfgArgs --check | Out-String
if ($LASTEXITCODE -ne 0) { throw "the settings file is not valid, nothing was changed: $check" }

Stop-Snippets
New-Item -ItemType Directory -Force (Join-Path $root 'bin') | Out-Null
for ($i = 0; ; $i++) {
    try { Copy-Item $src $exe -Force; break }
    catch { if ($i -ge 20) { throw }; Start-Sleep -Milliseconds 200 }
}

$stopped = Join-Path (Split-Path -Parent $cfgFile) 'stopped'
if (Test-Path $stopped) { Remove-Item $stopped -Force }

# Registered from XML because the plain command line cannot say "never stop it after 3 days".
$esc = { param($s) [System.Security.SecurityElement]::Escape($s) }
$start = (Get-Date).ToString('yyyy-MM-ddTHH:mm:00')
$xml = @"
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Keeps Snippets running: starts it every minute, does nothing when it is already up.</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <StartWhenAvailable>true</StartWhenAvailable>
    <!-- Every key typed waits for Snippets: normal priority, not the task default (below normal). -->
    <Priority>4</Priority>
    <Enabled>true</Enabled>
  </Settings>
  <Triggers>
    <TimeTrigger>
      <StartBoundary>$start</StartBoundary>
      <Repetition>
        <Interval>PT1M</Interval>
      </Repetition>
    </TimeTrigger>
  </Triggers>
  <Actions Context="Author">
    <Exec>
      <Command>$(& $esc $exe)</Command>
$(if ($Config) { "      <Arguments>--config `"$(& $esc $Config)`"</Arguments>" })
    </Exec>
  </Actions>
</Task>
"@
$xmlPath = Join-Path $env:TEMP 'snippets-task.xml'
[IO.File]::WriteAllText($xmlPath, $xml, [System.Text.Encoding]::Unicode)
schtasks /Create /TN $task /XML $xmlPath /F | Out-Null
$made = $LASTEXITCODE
Remove-Item $xmlPath -Force -ErrorAction SilentlyContinue
if ($made -ne 0) { throw 'could not create the scheduled task' }
schtasks /Run /TN $task | Out-Null
Start-Sleep -Seconds 2
if (Get-Process snippets -ErrorAction SilentlyContinue) {
    Write-Host "Snippets is running. Settings: the tray icon's Settings... ($cfgFile)"
} else {
    Write-Host 'The task is set, but Snippets is not running yet. It starts within a minute.'
}
