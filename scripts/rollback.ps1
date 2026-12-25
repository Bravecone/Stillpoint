<#
.SYNOPSIS
    Puts an earlier Stillpoint version back. Keeps settings and captures.
.DESCRIPTION
    Without -BackupName it uses the version before the installed one, and repeated rollbacks go
    further back. The version being replaced is saved first, so -BackupName can bring it back.
    A backup is checked before use. Backups made before 0.3.0 have no recorded hashes; for those
    only the version information can be checked. The scripts in tools\ stay as they are.
    Exit codes: 0 verified, 1 not rolled back, 3 incomplete, 4 rolled back but the tray icon was
    not confirmed, 5 not started because of unsaved edits or a capture in progress.
.EXAMPLE
    pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\rollback.ps1" -List
.EXAMPLE
    pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\rollback.ps1"
#>
[CmdletBinding()]
param(
    [string]$InstallDir = '',
    [string]$BackupName = '',
    [switch]$List,
    [switch]$NoLaunch,
    [switch]$ContinueWithUnsavedEdits,
    [string]$IsolatedRoot = ''
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')

$lock = $null
$changed = $false
$pending = $null
$restartOld = $false
try {
    if ($IsolatedRoot) { $NoLaunch = $true }
    $paths = Get-StillpointCanonicalPaths -InstallDir (Get-StillpointInstalledDir $InstallDir $PSScriptRoot) -IsolatedRoot $IsolatedRoot
    $before = Get-StillpointInstallState $paths
    $pending = Read-StillpointJson $paths.JournalPath
    $backups = @(Get-StillpointBackups $paths)

    if ($List) {
        Write-Host "INSTALLED: $($before.Version) - $($before.State)"
        if ($backups.Count -eq 0) { Write-Host 'BACKUP   : none' }
        foreach ($b in $backups) {
            $problems = @(Test-StillpointBackup $b)
            $note = if ($problems.Count -gt 0) { "DAMAGED: $($problems -join '; ')" }
                elseif ($b.Records.Count -eq 0) { 'usable; made without recorded hashes' }
                else { 'verified' }
            Write-Host "BACKUP   : $($b.Name) | $($b.Version) | $note"
        }
        exit 0
    }

    $lock = Enter-StillpointDeployment $paths
    Write-StillpointPendingUpdate $pending
    if ($BackupName) {
        $chosen = $backups | Where-Object { $_.Name -eq $BackupName } | Select-Object -First 1
        if (-not $chosen) { throw "There is no backup named $BackupName. Use -List to see them." }
        $problems = @(Test-StillpointBackup $chosen)
        if ($problems.Count -gt 0) { throw "The backup $BackupName is damaged: $($problems -join '; ')" }
    } else {
        $chosen = Select-StillpointRollback -Backups $backups -State $before -Journal $pending
        if (-not $chosen) { throw 'There is no older version to go back to. Use -List to see all backups and -BackupName to choose one. To go back to Aetherlight, use uninstall.ps1 -ReturnToAetherlight.' }
    }
    $old = Test-StillpointBinaries -BinDir $chosen.Path
    Write-Host "ROLLBACK : from $($before.Version) to $($old.ProductVersion) ($($chosen.Name))"

    $probe = Join-Path $paths.InstallDir 'stillpoint.exe'
    if (-not (Test-Path -LiteralPath $probe)) { $probe = $old.AppExe }
    if (-not (Confirm-StillpointNoUnsavedWork -Paths $paths -ProbeExe $probe -Continue:$ContinueWithUnsavedEdits)) { exit $StillpointExit.OpenEditors }
    $files = @('stillpoint.exe', 'stillpoint-settings.exe' | ForEach-Object {
        $r = New-StillpointFileRecord (Join-Path $chosen.Path $_) $_
        [PSCustomObject]@{ name = $_; sha256 = $r.sha256; size = $r.size; source = Join-Path $chosen.Path $_ }
    })
    $refused = @(Test-StillpointDestinations -Dir $paths.InstallDir -Names @($files | ForEach-Object { $_.name }))
    if ($refused.Count -gt 0) { throw "Windows refuses to create: $($refused -join ', '). Security software may still be blocking files that it removed earlier." }

    $saved = ''
    if ($before.HasBoth -and -not ($pending -and $pending.phase -eq 'replacing-files')) { $saved = New-StillpointBackup -Paths $paths -State $before -MadeBy 'rollback' }

    $restartOld = @(Get-StillpointRunningProcesses -Under $paths.IsolatedRoot | Where-Object { $_.Role -eq 'Tray' -and $_.Path -eq (Join-Path $paths.InstallDir 'stillpoint.exe') }).Count -gt 0
    Stop-StillpointInstances -Under $paths.IsolatedRoot -Reason rollback
    Set-StillpointJournal $paths 'rollback' 'replacing-files' $before.Version $old.ProductVersion $chosen.Name
    $changed = $true
    Install-StillpointFiles -InstallDir $paths.InstallDir -Files $files
    $restartOld = $false
    Set-StillpointJournal $paths 'rollback' 'registering' $before.Version $old.ProductVersion $chosen.Name

    # Everything except the two programs stays, with the hashes it was installed with.
    $others = @(Get-StillpointField $before.Manifest 'files' | Where-Object { $_ -and $_.name -notlike '*.exe' })
    Write-StillpointJson $paths.ManifestPath ([ordered]@{
        product_version  = $old.ProductVersion
        pe_version       = $old.PeVersion
        installed_at     = (Get-Date).ToString('o')
        install_dir      = $paths.InstallDir
        source_dir       = $chosen.Path
        previous_version = $before.Version
        previous_backup  = ''
        restored_from    = $chosen.Name
        files            = @($files | Select-Object name, sha256, size) + $others
    })
    $leftovers = @(Remove-StillpointLeftovers -InstallDir $paths.InstallDir)
    if (Test-Path -LiteralPath $paths.UninstallRegPath) {
        Set-ItemProperty -LiteralPath $paths.UninstallRegPath -Name 'DisplayVersion' -Value $old.ProductVersion -Type String
    }
    $after = Get-StillpointInstallState $paths
    $problems = @($after.Problems) + @(Test-StillpointRegistration -Paths $paths -Version $old.ProductVersion)
    if ($problems.Count -gt 0) { throw "The programs were replaced, but other parts of the installation are not in order: $($problems -join '; ')" }
    Remove-Item -LiteralPath $paths.JournalPath -Force
    $changed = $false
    Remove-StillpointOldBackups -Paths $paths -InUse @($chosen.Name, $saved)
    Write-StillpointLeftovers $leftovers
    Write-Host "KEPT     : $($paths.ConfigPath) and $($paths.CapturesDir)"
    Write-Host "ROLLBACK : done - $($old.ProductVersion)"
    if ($NoLaunch) { Write-Host 'STARTUP  : skipped'; exit 0 }
    $code = Write-StillpointStartup -ExePath (Join-Path $paths.InstallDir 'stillpoint.exe')
    $after = Get-StillpointInstallState $paths
    if ($after.State -ne 'verified') {
        Write-Host "ROLLBACK : INCOMPLETE - files disappeared or changed right after the rollback: $($after.Problems -join '; ')" -ForegroundColor Yellow
        exit $StillpointExit.Incomplete
    }
    exit $code
} catch {
    Write-Host "ROLLBACK : FAILED - $($_.Exception.Message)" -ForegroundColor Red
    $restored = $_.Exception.Data['StillpointState'] -eq 'restored'
    if ($changed -and -not ($restored -and -not $pending)) {
        Write-Host 'ROLLBACK : INCOMPLETE - run the installer to repair the installation.' -ForegroundColor Yellow
        exit $StillpointExit.Incomplete
    }
    if ($changed) {
        Remove-Item -LiteralPath $paths.JournalPath -Force -ErrorAction SilentlyContinue
        Write-Host "ROLLBACK : the previous files were put back and verified ($($before.Version))"
    } else { Write-Host 'ROLLBACK : the installed files were not changed' }
    if ($restartOld -and $before.HasBoth) { $null = Write-StillpointStartup -ExePath (Join-Path $paths.InstallDir 'stillpoint.exe') }
    exit $StillpointExit.NotDone
} finally {
    Exit-StillpointDeployment $lock
}
