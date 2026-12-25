<#
.SYNOPSIS
    Checks the installed Stillpoint and changes nothing: files, unfinished updates, shortcuts,
    registry values, backups, and the running tray host.
.DESCRIPTION
    Useful some time after an update, because security software can remove files later.
    Exit codes: 0 all in order, 1 not installed, 3 incomplete, 4 files in order but no tray icon
    confirmed on the desktop.
#>
[CmdletBinding()]
param([string]$InstallDir = '', [switch]$SkipTray, [switch]$Json, [string]$IsolatedRoot = '')

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')

$paths = Get-StillpointCanonicalPaths -InstallDir (Get-StillpointInstalledDir $InstallDir $PSScriptRoot) -IsolatedRoot $IsolatedRoot
if ($IsolatedRoot) { $SkipTray = $true }
$state = Get-StillpointInstallState $paths
$pending = Read-StillpointJson $paths.JournalPath
$leftovers = @(Get-StillpointLeftovers $paths.InstallDir | ForEach-Object { $_.Name })
$registration = @(if ($state.State -ne 'absent') { Test-StillpointRegistration -Paths $paths -Version $state.Version })
$backups = @(Get-StillpointBackups $paths | ForEach-Object {
    $problems = @(Test-StillpointBackup $_)
    [PSCustomObject]@{ name = $_.Name; version = $_.Version; hashes_recorded = ($_.Records.Count -gt 0); problems = $problems }
})

$tray = 'not checked'
if (-not $SkipTray -and $state.HasBoth) {
    $app = Join-Path $paths.InstallDir 'stillpoint.exe'
    $process = Get-StillpointRunningProcesses | Where-Object { $_.Role -eq 'Tray' } | Select-Object -First 1
    if (-not $process) { $tray = 'not running' }
    elseif ($process.Path -ne $app) { $tray = "another copy is running: $($process.Path)" }
    else {
        $report = try { Get-UserDesktopReport -FilePath $app -Switch '--health' } catch { $null }
        $tray = if (Get-StillpointField $report 'healthy') { 'visible' } else { 'running, but not confirmed on the desktop' }
    }
}

# When the last finished run ended, and whether Stillpoint wrote that itself or it was concluded.
$lastEnd = if (-not $IsolatedRoot) {
    $runs = @(Get-StillpointField (Read-StillpointJson (Join-Path (Get-StillpointDataDir -AppDir $paths.InstallDir) 'lifecycle.json')) 'runs')
    $runs | Where-Object { Get-StillpointField $_ 'end' } | Select-Object -Last 1
}

$code = if ($state.State -eq 'absent') { $StillpointExit.NotDone }
    elseif ($pending -or $state.State -in 'incomplete', 'changed' -or $registration.Count -gt 0) { $StillpointExit.Incomplete }
    elseif (-not $SkipTray -and $tray -ne 'visible') { $StillpointExit.NotVisible }
    else { $StillpointExit.Verified }

if ($Json) {
    [ordered]@{
        install_dir = $paths.InstallDir; version = $state.Version; files = $state.State; file_problems = @($state.Problems)
        pending_update = $pending; leftovers = $leftovers; registration_problems = $registration
        backups = $backups; tray = $tray; last_end = (Get-StillpointField $lastEnd 'end'); exit_code = $code
    } | ConvertTo-Json -Depth 6
    exit $code
}
Write-Host "FOLDER   : $($paths.InstallDir)"
Write-Host "FILES    : $($state.State)$(if ($state.Version) { " - $($state.Version)" })"
if ($state.State -eq 'unrecorded') { Write-Host 'FILES    : installed by a version that recorded no hashes, so changes cannot be detected' }
foreach ($p in $state.Problems) { Write-Host "FILES    : $p" -ForegroundColor Yellow }
Write-StillpointPendingUpdate $pending
foreach ($n in $leftovers) { Write-Host "LEFTOVER : $n (the next update removes it if no window uses it)" }
foreach ($p in $registration) { Write-Host "WINDOWS  : $p" -ForegroundColor Yellow }
foreach ($b in $backups) {
    $note = if ($b.problems.Count -gt 0) { "DAMAGED: $($b.problems -join '; ')" } elseif ($b.hashes_recorded) { 'verified' } else { 'usable; made without recorded hashes' }
    Write-Host "BACKUP   : $($b.name) | $note"
}
$former = Get-FormerPaths $paths
$formerVersion = Get-FormerVersion $former
if ($formerVersion) {
    $trouble = @(Test-FormerInstallation $former)
    Write-Host "FORMER   : Aetherlight $formerVersion is still installed; going back is $(if ($trouble.Count) { "not possible: $($trouble -join '; ')" } else { 'possible' })"
    if (-not $SkipTray -and @(Get-StillpointRunningProcesses -Former | Where-Object { $_.Role -eq 'Tray' }).Count -gt 0) {
        Write-Host 'FORMER   : Aetherlight is running too, and both want the same hotkeys. Quit one of them.' -ForegroundColor Yellow
    }
}
Write-Host "TRAY     : $tray"
if ($lastEnd) { Write-Host "LAST END : $($lastEnd.end.at) - $($lastEnd.end.reason -replace '_', ' ') ($($lastEnd.end.certainty)); all: stillpoint.exe --history" }
if ($code -eq $StillpointExit.Incomplete) { Write-Host 'RESULT   : INCOMPLETE - run the installer again to repair it.' -ForegroundColor Yellow }
elseif ($code -eq $StillpointExit.NotDone) { Write-Host 'RESULT   : not installed' }
else { Write-Host 'RESULT   : the installation is in order' }
exit $code
