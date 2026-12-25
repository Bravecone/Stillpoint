<#
.SYNOPSIS
    Restarts Stillpoint on the user's desktop and checks the tray icon there.
.DESCRIPTION
    Checks the installed files first, so that a working tray host is not stopped for a damaged
    installation. Leaves Image Editor windows open.
    -Notify shows a message box if it fails; the Start menu shortcut runs without a window.
    Exit codes: 0 verified, 1 not restarted, 3 files are missing or changed, 4 tray icon not
    confirmed.
.EXAMPLE
    pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\restart.ps1"
.EXAMPLE
    pwsh -NoProfile -File .\scripts\restart.ps1 -Dev
#>
[CmdletBinding()]
param([string]$InstallDir = '', [switch]$Dev, [switch]$Notify)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')

$lock = $null
$code = $StillpointExit.NotDone
$message = ''
try {
    $dir = if ($Dev) { Join-Path (Get-StillpointProjectRoot) 'dist\Stillpoint-dev' } else { Get-StillpointInstalledDir $InstallDir $PSScriptRoot }
    $paths = Get-StillpointCanonicalPaths -InstallDir $dir
    $lock = Enter-StillpointDeployment $paths
    Write-Host "FOLDER   : $($paths.InstallDir)"
    $state = if ($Dev) { $null } else { Get-StillpointInstallState $paths }
    if ($state -and $state.State -in 'absent', 'incomplete', 'changed') {
        foreach ($p in $state.Problems) { Write-Host "FILES    : $p" -ForegroundColor Yellow }
        $code = $StillpointExit.Incomplete
        $message = "Stillpoint was not restarted, because its installation is $($state.State). Run the installer to repair it."
    } else {
        $null = Test-StillpointBinaries -BinDir $paths.InstallDir
        Stop-StillpointInstances -Channel ([string](Get-StillpointChannel (Join-Path $paths.InstallDir 'stillpoint.exe'))) -Reason restart
        $code = Write-StillpointStartup -ExePath (Join-Path $paths.InstallDir 'stillpoint.exe')
        if ($code -ne 0) { $message = 'Stillpoint was started, but its tray icon could not be confirmed.' }
    }
} catch {
    $message = "Stillpoint could not be restarted: $($_.Exception.Message)"
} finally {
    Exit-StillpointDeployment $lock
}
if ($message) {
    Write-Host "RESTART  : $message" -ForegroundColor Yellow
    if ($Notify) { $null = (New-Object -ComObject WScript.Shell).Popup($message, 0, 'Stillpoint', 48) }
}
exit $code
