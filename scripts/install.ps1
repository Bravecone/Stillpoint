<#
.SYNOPSIS
    Installs or updates Stillpoint for the current user in %LOCALAPPDATA%\Programs\Stillpoint.
.DESCRIPTION
    Runs from an unpacked setup package or from the repository (installs target\release).
    Before changing anything it checks the package, looks for unsaved edits, tests that every
    file can be written, and saves the installed version in %LOCALAPPDATA%\Programs\StillpointBackups.
    Then it replaces all files together, or none. Afterwards it checks files, shortcuts, and
    registry values against what should be there, starts Stillpoint, and checks the files again.
    Keeps config.toml, captures\, save folders, and the Windows Startup choice. Never closes an
    Image Editor window. Needs no administrator rights.
    If Aetherlight (the name before 0.4) is installed, its settings and captures are copied, and
    its shortcuts and Windows Startup entry are set aside. It stays installed, so that
    "uninstall.ps1 -ReturnToAetherlight" can go back.
    Exit codes:
      0  installed and verified
      1  not installed; nothing changed, or the previous files are back and verified
      3  incomplete: files or registration are missing or wrong. See the messages; run it again
      4  installed and verified, but the tray icon was not confirmed on the desktop
      5  not started, because of unsaved edits or a capture in progress
.PARAMETER CheckOnly
    Does all checks that come before a change, reports the result, and stops. Installs nothing.
.PARAMETER ContinueWithUnsavedEdits
    Updates although an Image Editor may have unsaved edits. Its window stays open.
.PARAMETER IsolatedRoot
    For tests: keeps files, shortcuts, and registry values away from the real installation.
#>
[CmdletBinding()]
param(
    [string]$SourceDir = '',
    [string]$InstallDir = '',
    [switch]$EnableStartup,
    [switch]$DisableStartup,
    [switch]$NoLaunch,
    [switch]$SkipBackup,
    [switch]$CheckOnly,
    [switch]$ContinueWithUnsavedEdits,
    [string]$IsolatedRoot = ''
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')

$lock = $null
$changed = $false      # program files may differ from before
$wasRunning = $false
$pending = $null
$restartOld = $false
$restartFormer = $false
try {
    if ($EnableStartup -and $DisableStartup) { throw 'Use either -EnableStartup or -DisableStartup, not both.' }
    if ($IsolatedRoot) { $NoLaunch = $true }
    $paths = Get-StillpointCanonicalPaths -InstallDir $InstallDir -IsolatedRoot $IsolatedRoot
    $lock = Enter-StillpointDeployment $paths

    # 1. What will be installed. Packages keep the scripts in tools\, the repository in scripts\.
    $isPackage = (Split-Path -Leaf $PSScriptRoot) -eq 'tools'
    $names = @('stillpoint.exe', 'stillpoint-settings.exe', 'README.txt', 'config.example.toml', 'THIRD-PARTY-NOTICES.txt', 'LICENSE.txt') +
        @('InteractiveLaunch.psm1', 'stillpoint-common.ps1', 'status.ps1', 'restart.ps1', 'rollback.ps1', 'uninstall.ps1' | ForEach-Object { "tools\$_" })
    if ($isPackage) {
        if (-not $SourceDir) { $SourceDir = Split-Path -Parent $PSScriptRoot }
        $SourceDir = (Resolve-Path -LiteralPath $SourceDir).ProviderPath.TrimEnd('\')
        $release = Assert-StillpointRelease $SourceDir
        $files = @(foreach ($n in $names) {
            $r = @($release.files | Where-Object { $_.name -eq $n })
            if ($r.Count -ne 1) { throw "release-manifest.json does not list $n." }
            [PSCustomObject]@{ name = $n; sha256 = $r[0].sha256; size = $r[0].size; source = Join-Path $SourceDir $n }
        })
        Write-Host "PACKAGE  : complete, all $(@($release.files).Count) files match their recorded hashes"
    } else {
        $root = Get-StillpointProjectRoot
        if (-not $SourceDir) { $SourceDir = Join-Path $root 'target\release' }
        $SourceDir = (Resolve-Path -LiteralPath $SourceDir).ProviderPath.TrimEnd('\')
        $files = @(foreach ($n in $names) {
            $from = if ($n -like '*.exe') { Join-Path $SourceDir $n }
                elseif ($n -like 'tools\*') { Join-Path $PSScriptRoot (Split-Path -Leaf $n) }
                elseif ($n -eq 'README.txt') { Join-Path $root 'docs\README-USER.txt' }
                elseif ($n -in 'THIRD-PARTY-NOTICES.txt', 'LICENSE.txt') { Join-Path $root $n }
                else { Join-Path $root "docs\$n" }
            $r = New-StillpointFileRecord $from $n
            [PSCustomObject]@{ name = $n; sha256 = $r.sha256; size = $r.size; source = $from }
        })
    }
    if ($SourceDir -eq $paths.InstallDir) { throw 'The source folder is the installed folder. Run the installer from a setup package or the repository.' }
    $new = Test-StillpointBinaries -BinDir $SourceDir
    $channel = Get-StillpointChannel $new.AppExe
    if ($channel) { throw "This is a test build ($channel). It must not replace the installed Stillpoint. Nothing was changed." }
    Write-Host "BINARIES : valid - $($new.ProductVersion) (PE $($new.PeVersion))"
    if (-not $isPackage) { Write-StillpointStaleBuildWarning -ProjectRoot $root -BinDir $SourceDir }
    Write-Host "TARGET   : $($paths.InstallDir)"

    # 2. What is there now.
    $before = Get-StillpointInstallState $paths
    $pending = Read-StillpointJson $paths.JournalPath
    Write-StillpointPendingUpdate $pending
    if ($before.State -eq 'absent') { Write-Host 'CURRENT  : not installed' }
    else { Write-Host "CURRENT  : $($before.Version) - $($before.State)" }
    foreach ($p in $before.Problems) { Write-Host "CURRENT  : $p" -ForegroundColor Yellow }
    $target = Join-Path $paths.InstallDir 'stillpoint.exe'
    # A damaged file of ours has no name at all and may be replaced.
    if ((Test-Path -LiteralPath $target) -and (Get-Item -LiteralPath $target).VersionInfo.FileDescription -and -not (Test-StillpointProgram $target)) { throw "$target belongs to another product. Nothing was changed." }
    $former = Get-FormerPaths $paths
    $formerVersion = Get-FormerVersion $former
    if ($formerVersion) { Write-Host "FORMER   : Aetherlight $formerVersion is installed; Stillpoint takes over from it" }

    # 3. Reasons not to start.
    if (-not (Confirm-StillpointNoUnsavedWork -Paths $paths -ProbeExe $new.AppExe -Continue:$ContinueWithUnsavedEdits)) {
        exit $StillpointExit.OpenEditors
    }
    # Aetherlight can only be asked by an Aetherlight build. Without one the answer is "unknown".
    $probe = if ($formerVersion) { $former.App } else { $new.AppExe }
    if (-not (Confirm-StillpointNoUnsavedWork -Paths $paths -ProbeExe $probe -Continue:$ContinueWithUnsavedEdits -Former)) {
        exit $StillpointExit.OpenEditors
    }
    $refused = @(Test-StillpointDestinations -Dir $paths.InstallDir -Names $names) +
        @(Test-StillpointDestinations -Dir $paths.StartMenuDir -Names $StillpointShortcuts)
    if ($refused.Count -gt 0) {
        foreach ($p in $refused) { Write-Host "BLOCKED  : Windows refuses to create $p" -ForegroundColor Yellow }
        throw 'Some files cannot be created. Security software may still be blocking files that it removed earlier; check its history for Stillpoint.'
    }

    if ($CheckOnly) {
        Write-Host 'CHECK    : ready to install; nothing was changed'
        exit $StillpointExit.Verified
    }

    # 4. Save the installed version. A half-updated one is not worth keeping.
    $backup = ''
    if ($pending -and $pending.phase -eq 'replacing-files') { $backup = [string]$pending.backup }
    elseif ($before.State -ne 'absent' -and -not $before.HasBoth) { Write-Host 'BACKUP   : skipped, because the installed version is incomplete' -ForegroundColor Yellow }
    elseif ($before.HasBoth -and -not $SkipBackup) { $backup = New-StillpointBackup -Paths $paths -State $before }

    # 5. Replace the files.
    $running = @(Get-StillpointRunningProcesses -Under $paths.IsolatedRoot)
    $wasRunning = @($running | Where-Object { $_.Role -eq 'Tray' -and $_.Path -eq (Join-Path $paths.InstallDir 'stillpoint.exe') }).Count -gt 0
    $restartOld = $wasRunning
    Stop-StillpointInstances -Under $paths.IsolatedRoot -Reason update
    $restartFormer = @(Get-StillpointRunningProcesses -Under $paths.IsolatedRoot -Former | Where-Object { $_.Role -eq 'Tray' -and $_.Path -eq $former.App }).Count -gt 0
    Stop-StillpointInstances -Under $paths.IsolatedRoot -Former
    Set-StillpointJournal $paths 'update' 'replacing-files' $before.Version $new.ProductVersion $backup
    $changed = $true
    Install-StillpointFiles -InstallDir $paths.InstallDir -Files $files
    $restartOld = $false
    Set-StillpointJournal $paths 'update' 'registering' $before.Version $new.ProductVersion $backup

    $manifest = [ordered]@{
        product_version  = $new.ProductVersion
        pe_version       = $new.PeVersion
        installed_at     = (Get-Date).ToString('o')
        install_dir      = $paths.InstallDir
        source_dir       = $SourceDir
        previous_version = $before.Version
        previous_backup  = $backup
        restored_from    = ''
        files            = @($files | Select-Object name, sha256, size)
    }
    Write-StillpointJson $paths.ManifestPath $manifest
    $leftovers = @(Remove-StillpointLeftovers -InstallDir $paths.InstallDir)

    # 6. Settings from Aetherlight, shortcuts, Installed Apps, Windows Startup.
    Copy-FormerUserData -Paths $paths -Former $former
    $app = Join-Path $paths.InstallDir 'stillpoint.exe'
    $settings = Join-Path $paths.InstallDir 'stillpoint-settings.exe'
    $psHost = Get-PowerShellHostExecutable
    $link = @{ WorkingDirectory = $paths.InstallDir; IconLocation = "$app,0" }
    Set-StillpointShortcut @link -ShortcutPath (Join-Path $paths.StartMenuDir 'Stillpoint.lnk') -TargetPath $app -Description 'Launch Stillpoint in the system tray'
    Set-StillpointShortcut @link -ShortcutPath (Join-Path $paths.StartMenuDir 'Stillpoint Image Editor.lnk') -TargetPath $app -Arguments '--editor' -Description 'Open Stillpoint Image Editor'
    Set-StillpointShortcut -WorkingDirectory $paths.InstallDir -IconLocation "$settings,0" -ShortcutPath (Join-Path $paths.StartMenuDir 'Stillpoint Settings.lnk') -TargetPath $settings -Description 'Configure Stillpoint hotkeys, output, and startup'
    Set-StillpointShortcut @link -ShortcutPath (Join-Path $paths.StartMenuDir 'Restart Stillpoint.lnk') -TargetPath $psHost `
        -Arguments ('-NoProfile -WindowStyle Hidden -File "{0}" -Notify' -f (Join-Path $paths.ToolsDir 'restart.ps1')) `
        -Description 'Cleanly restart Stillpoint in the system tray' -WindowStyle 7

    if (-not (Test-Path -LiteralPath $paths.UninstallRegPath)) { New-Item -Path $paths.UninstallRegPath -Force | Out-Null }
    $kb = [int][Math]::Ceiling((Get-Item -LiteralPath $app, $settings | Measure-Object Length -Sum).Sum / 1024.0)
    $entry = [ordered]@{
        DisplayName = 'Stillpoint'; DisplayVersion = $new.ProductVersion; Publisher = 'Bravecone'
        DisplayIcon = "$app,0"; InstallLocation = $paths.InstallDir; EstimatedSize = $kb; NoModify = 1; NoRepair = 1
        UninstallString = '"{0}" -NoProfile -File "{1}"' -f $psHost, (Join-Path $paths.ToolsDir 'uninstall.ps1')
    }
    foreach ($name in $entry.Keys) {
        $type = if ($entry[$name] -is [int]) { 'DWord' } else { 'String' }
        Set-ItemProperty -LiteralPath $paths.UninstallRegPath -Name $name -Value $entry[$name] -Type $type
    }

    # Set by an installation from Settings. After a rollback to before 0.11 it would do nothing.
    Remove-ItemProperty -LiteralPath $paths.UninstallRegPath -Name 'QuietUninstallString' -ErrorAction SilentlyContinue

    $existing = Get-StillpointRegistryValue $paths.RunRegPath $paths.RunRegName
    if (-not $existing) { $existing = Get-StillpointRegistryValue $former.RunRegPath $former.RunRegName }
    if ($DisableStartup) {
        if ($null -ne (Get-StillpointRegistryValue $paths.RunRegPath $paths.RunRegName)) { Remove-ItemProperty -LiteralPath $paths.RunRegPath -Name $paths.RunRegName }
        Write-Host 'WINDOWS STARTUP: off'
    } elseif ($EnableStartup -or $existing) {
        if (-not (Test-Path -LiteralPath $paths.RunRegPath)) { New-Item -Path $paths.RunRegPath -Force | Out-Null }
        Set-ItemProperty -LiteralPath $paths.RunRegPath -Name $paths.RunRegName -Value "`"$app`"" -Type String
        Write-Host "WINDOWS STARTUP: on$(if (-not $EnableStartup) { ' (kept)' })"
    } else {
        Write-Host 'WINDOWS STARTUP: off (turn it on in Settings, or with -EnableStartup)'
    }

    Save-FormerRegistration $former
    $restartFormer = $false

    # 7. Check the result, not the steps.
    $after = Get-StillpointInstallState $paths
    $problems = @($after.Problems) + @(Test-StillpointRegistration -Paths $paths -Version $new.ProductVersion)
    if ($after.State -ne 'verified' -or $problems.Count -gt 0) { throw "The installation is not complete: $($problems -join '; ')" }
    Remove-Item -LiteralPath $paths.JournalPath -Force
    $changed = $false
    Remove-StillpointOldBackups -Paths $paths -InUse @($backup)
    Write-StillpointLeftovers $leftovers
    foreach ($e in @(Get-StillpointRunningProcesses -Under $paths.IsolatedRoot | Where-Object { $_.Role -eq 'Editor' })) {
        Write-Host "EDITOR   : PID $($e.Id) stays open and uses the version it was started with."
    }
    Write-Host "KEPT     : $($paths.ConfigPath) and $($paths.CapturesDir)"
    Write-Host "INSTALL  : done - $($new.ProductVersion), $($files.Count) files verified"

    $code = $StillpointExit.Verified
    if ($NoLaunch) {
        Write-Host "STARTUP  : skipped$(if ($wasRunning) { '. Stillpoint was running before and is now stopped' })"
    } else {
        $code = Write-StillpointStartup -ExePath $app
        # Security software can remove files after they were installed and checked.
        $after = Get-StillpointInstallState $paths
        if ($after.State -ne 'verified') {
            foreach ($p in $after.Problems) { Write-Host "FILES    : $p" -ForegroundColor Yellow }
            Write-Host 'INSTALL  : INCOMPLETE - files disappeared or changed right after installation. Check the history of your security software.' -ForegroundColor Yellow
            exit $StillpointExit.Incomplete
        }
        Write-Host "FILES    : still intact after startup. To check again later: $(Join-Path $paths.ToolsDir 'status.ps1')"
    }
    exit $code
} catch {
    Write-Host "INSTALL  : FAILED - $($_.Exception.Message)" -ForegroundColor Red
    if ($restartFormer) { try { Start-OnUserDesktop -FilePath $former.App; Write-Host 'FORMER   : Aetherlight was started again' } catch { } }
    $restored = $_.Exception.Data['StillpointState'] -eq 'restored'
    if ($changed -and -not ($restored -and -not $pending)) {
        # The journal stays, so that the next run knows about this.
        Write-Host 'INSTALL  : INCOMPLETE - run the installer again to finish, or tools\rollback.ps1 to go back.' -ForegroundColor Yellow
        exit $StillpointExit.Incomplete
    }
    if ($changed) {
        Remove-Item -LiteralPath $paths.JournalPath -Force -ErrorAction SilentlyContinue
        Write-Host "INSTALL  : the previous files were put back and verified ($($before.Version))"
        if ($before.State -in 'incomplete', 'changed') { Write-Host "INSTALL  : they were already $($before.State) before this run" -ForegroundColor Yellow }
    } else {
        Write-Host 'INSTALL  : the installed files were not changed'
    }
    if ($restartOld -and $before.HasBoth) { $null = Write-StillpointStartup -ExePath (Join-Path $paths.InstallDir 'stillpoint.exe') }
    exit $StillpointExit.NotDone
} finally {
    Exit-StillpointDeployment $lock
}
