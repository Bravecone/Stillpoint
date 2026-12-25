<#
.SYNOPSIS
    Copies the release build to dist\Stillpoint-dev and starts it on the user's desktop.
.DESCRIPTION
    Separate from the everyday installation; keeps config.toml and captures\. Needs a build made
    with STILLPOINT_CHANNEL and stops only a running build of the same channel. Uses the same
    checks and all-or-nothing file replacement as install.ps1, but makes no backup.
    Exit codes: 0 verified, 1 not deployed, 3 incomplete, 4 deployed but the tray icon was not
    confirmed, 5 not started because of unsaved edits or a capture in progress.
#>
[CmdletBinding()]
param([string]$SourceDir = '', [string]$DeployDir = '', [switch]$NoLaunch, [switch]$ContinueWithUnsavedEdits)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')

$lock = $null
$changed = $false
try {
    $root = Get-StillpointProjectRoot
    if (-not $SourceDir) { $SourceDir = Join-Path $root 'target\release' }
    if (-not $DeployDir) { $DeployDir = Join-Path $root 'dist\Stillpoint-dev' }
    $paths = Get-StillpointCanonicalPaths -InstallDir $DeployDir
    $lock = Enter-StillpointDeployment $paths
    $new = Test-StillpointBinaries -BinDir $SourceDir
    # An ordinary build shares its lock, settings, and shortcuts with the installed Stillpoint.
    $channel = [string](Get-StillpointChannel $new.AppExe)
    if (-not $channel) { throw 'This build is not separate from the installed Stillpoint. Set STILLPOINT_CHANNEL (for example "dev") and build again. Nothing was changed.' }
    Write-Host "BINARIES : valid - $($new.ProductVersion) (PE $($new.PeVersion))"
    Write-StillpointStaleBuildWarning -ProjectRoot $root -BinDir $SourceDir
    $sources = [ordered]@{
        'stillpoint.exe' = $new.AppExe; 'stillpoint-settings.exe' = $new.SettingsExe
        'README.txt' = Join-Path $root 'docs\README-USER.txt'; 'config.example.toml' = Join-Path $root 'docs\config.example.toml'; 'THIRD-PARTY-NOTICES.txt' = Join-Path $root 'THIRD-PARTY-NOTICES.txt'; 'LICENSE.txt' = Join-Path $root 'LICENSE.txt'
    }
    $files = @(foreach ($n in $sources.Keys) {
        $r = New-StillpointFileRecord $sources[$n] $n
        [PSCustomObject]@{ name = $n; sha256 = $r.sha256; size = $r.size; source = $sources[$n] }
    })
    if (-not (Confirm-StillpointNoUnsavedWork -Paths $paths -ProbeExe $new.AppExe -Continue:$ContinueWithUnsavedEdits -Channel $channel)) { exit $StillpointExit.OpenEditors }
    $refused = @(Test-StillpointDestinations -Dir $paths.InstallDir -Names @($sources.Keys))
    if ($refused.Count -gt 0) { throw "Windows refuses to create: $($refused -join ', '). Security software may still be blocking files that it removed earlier." }
    Stop-StillpointInstances -Channel $channel -Reason deploy
    $changed = $true
    Install-StillpointFiles -InstallDir $paths.InstallDir -Files $files
    $changed = $false
    Write-StillpointLeftovers @(Remove-StillpointLeftovers -InstallDir $paths.InstallDir)
    Write-Host "DEPLOY   : done - $($new.ProductVersion) in $($paths.InstallDir)"
    if ($NoLaunch) { Write-Host 'STARTUP  : skipped'; exit 0 }
    $code = Write-StillpointStartup -ExePath (Join-Path $paths.InstallDir 'stillpoint.exe')
    $problems = @(Test-StillpointFileRecords -Dir $paths.InstallDir -Records $files)
    if ($problems.Count -gt 0) {
        Write-Host "DEPLOY   : INCOMPLETE - files disappeared or changed right after deployment: $($problems -join '; ')" -ForegroundColor Yellow
        exit $StillpointExit.Incomplete
    }
    exit $code
} catch {
    Write-Host "DEPLOY   : FAILED - $($_.Exception.Message)" -ForegroundColor Red
    if ($changed -and $_.Exception.Data['StillpointState'] -ne 'restored') { exit $StillpointExit.Incomplete }
    exit $StillpointExit.NotDone
} finally {
    Exit-StillpointDeployment $lock
}
