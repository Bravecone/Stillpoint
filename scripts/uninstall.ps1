<#
.SYNOPSIS
    Removes the per-user Stillpoint installation. Keeps settings and captures.
.DESCRIPTION
    Removes the installed files, backups, Start menu shortcuts, Windows Startup entry, and
    Installed Apps entry. Files in the install folder that the installer did not create, such as
    a config.toml or captures\, are kept and listed.
    Exit codes: 0 removed, 1 nothing changed, 3 some parts could not be removed (listed),
    5 not started because an Image Editor is open.
.PARAMETER KeepBackups
    Keeps the saved earlier versions.
.PARAMETER RemoveUserData
    Also deletes %LOCALAPPDATA%\Stillpoint with settings and captures. A different save folder
    chosen in the settings is never touched.
.PARAMETER ReturnToAetherlight
    Removes Stillpoint and puts Aetherlight, the version before the new name, back into use with
    its own settings. Keeps the backups. Changes nothing if Aetherlight is missing or damaged.
#>
[CmdletBinding()]
param([string]$InstallDir = '', [switch]$KeepBackups, [switch]$RemoveUserData, [switch]$ReturnToAetherlight, [string]$IsolatedRoot = '')

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')

$lock = $null
$started = $false
try {
    $paths = Get-StillpointCanonicalPaths -InstallDir (Get-StillpointInstalledDir $InstallDir $PSScriptRoot) -IsolatedRoot $IsolatedRoot
    $lock = Enter-StillpointDeployment $paths
    Write-Host "FOLDER   : $($paths.InstallDir)"
    $editors = @(Get-StillpointRunningProcesses -Under $paths.InstallDir | Where-Object { $_.Role -eq 'Editor' })
    if ($editors.Count -gt 0) {
        Write-Host "Nothing was changed. Save your work and close the Image Editor first (PID $(($editors | ForEach-Object { $_.Id }) -join ', '))." -ForegroundColor Yellow
        exit $StillpointExit.OpenEditors
    }
    $former = Get-FormerPaths $paths
    if ($ReturnToAetherlight) {
        $problems = @(Test-FormerInstallation $former)
        if ($problems.Count -gt 0) { throw "Going back to Aetherlight is not possible: $($problems -join '; ')" }
        $KeepBackups = $true
    }
    # The scripts may run from the folder that is about to go.
    Set-Location -LiteralPath ([IO.Path]::GetTempPath())
    Stop-StillpointInstances -Under $paths.IsolatedRoot -Reason uninstall
    $started = $true

    $failed = @()
    $remove = {
        param([string]$Path)
        if (-not (Test-Path -LiteralPath $Path)) { return }
        try { Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction Stop } catch { "$Path ($($_.Exception.Message))" }
    }
    if ($null -ne (Get-StillpointRegistryValue $paths.RunRegPath $paths.RunRegName)) {
        try { Remove-ItemProperty -LiteralPath $paths.RunRegPath -Name $paths.RunRegName -ErrorAction Stop } catch { $failed += "Windows Startup entry ($($_.Exception.Message))" }
    }
    $failed += @(& $remove $paths.UninstallRegPath)
    $failed += @(& $remove $paths.StartMenuDir)

    # Only what the installer created, never the whole folder unseen.
    $manifest = Read-StillpointJson $paths.ManifestPath
    $names = @('stillpoint.exe', 'stillpoint-settings.exe', 'README.txt', 'config.example.toml', 'THIRD-PARTY-NOTICES.txt', 'LICENSE.txt', 'install-manifest.json') +
        @('InteractiveLaunch.psm1', 'stillpoint-common.ps1', 'status.ps1', 'restart.ps1', 'rollback.ps1', 'uninstall.ps1' | ForEach-Object { "tools\$_" }) +
        @(Get-StillpointField $manifest 'files' | Where-Object { $_ -and (Test-StillpointRelativeName $_.name) } | ForEach-Object { $_.name })
    foreach ($n in $names | Select-Object -Unique) { $failed += @(& $remove (Join-Path $paths.InstallDir $n)) }
    foreach ($f in @(Get-StillpointLeftovers $paths.InstallDir)) { $failed += @(& $remove $f.FullName) }
    if ($KeepBackups) { Write-Host "KEPT     : backups in $($paths.BackupsDir)" }
    else {
        foreach ($b in @(Get-StillpointBackups $paths)) { $failed += @(& $remove $b.Path) }
        if (Test-Path -LiteralPath $paths.BackupsDir) {
            foreach ($d in @(Get-ChildItem -LiteralPath $paths.BackupsDir -Directory -Filter '*.partial')) { $failed += @(& $remove $d.FullName) }
        }
    }
    # Aetherlight stays usable, but only -ReturnToAetherlight lets it start with Windows again.
    $formerVersion = Get-FormerVersion $former
    if ($formerVersion) {
        try { Restore-FormerRegistration $former -ShortcutsOnly:(-not $ReturnToAetherlight) } catch { $failed += "Aetherlight's shortcuts or Windows Startup entry ($($_.Exception.Message))" }
    } else { $failed += @(& $remove $former.RecordPath); $failed += @(& $remove $former.ShortcutsDir) }
    $failed += @(& $remove $paths.JournalPath)
    foreach ($dir in $paths.ToolsDir, $paths.LegacyBackupsDir, $paths.InstallDir, $paths.BackupsDir) {
        if ((Test-Path -LiteralPath $dir) -and @(Get-ChildItem -LiteralPath $dir -Force).Count -eq 0) { $failed += @(& $remove $dir) }
    }
    if (Test-Path -LiteralPath $paths.InstallDir) {
        foreach ($f in Get-ChildItem -LiteralPath $paths.InstallDir -Force) { Write-Host "KEPT     : $($f.FullName)" }
    }

    if ($RemoveUserData) {
        $failed += @(& $remove $paths.UserDataDir)
    } else {
        $failed += @(& $remove $paths.RuntimeStatus)
        Write-Host "KEPT     : $($paths.ConfigPath) and $($paths.CapturesDir)"
    }
    $failed = @($failed | Where-Object { $_ })
    if ($failed.Count -gt 0) {
        foreach ($f in $failed) { Write-Host "NOT REMOVED: $f" -ForegroundColor Yellow }
        Write-Host 'UNINSTALL: INCOMPLETE - remove the parts listed above by hand, or run this again.' -ForegroundColor Yellow
        exit $StillpointExit.Incomplete
    }
    Write-Host 'UNINSTALL: done'
    if ($ReturnToAetherlight) {
        Write-Host "FORMER   : Aetherlight $formerVersion is back, with its own settings in $($former.DataDir)"
        $restart = Join-Path $former.InstallDir 'tools\restart.ps1'
        if ($paths.IsolatedRoot) { Write-Host 'STARTUP  : skipped' }
        elseif (Test-Path -LiteralPath $restart) { & (Get-PowerShellHostExecutable) -NoProfile -File $restart; exit $LASTEXITCODE }
        else { Start-OnUserDesktop -FilePath $former.App; Write-Host 'STARTUP  : Aetherlight was started; look for its tray icon' }
    } elseif ($formerVersion) {
        Write-Host "FORMER   : Aetherlight $formerVersion is still installed, with its shortcuts. It can be removed under Installed Apps."
    }
    exit 0
} catch {
    Write-Host "UNINSTALL: FAILED - $($_.Exception.Message)" -ForegroundColor Red
    if ($started) { exit $StillpointExit.Incomplete }
    exit $StillpointExit.NotDone
} finally {
    Exit-StillpointDeployment $lock
}
