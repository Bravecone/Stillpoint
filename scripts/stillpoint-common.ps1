<#
.SYNOPSIS
    Shared helpers for Stillpoint's install, status, restart, rollback, uninstall, packaging,
    and dev deployment scripts (Windows PowerShell 5.1 and PowerShell 7).
#>

Set-StrictMode -Version Latest

Import-Module (Join-Path $PSScriptRoot 'InteractiveLaunch.psm1') -Force

# Exit codes shared by install.ps1, rollback.ps1, uninstall.ps1, deploy-dev.ps1 and status.ps1.
$StillpointExit = @{
    Verified    = 0  # everything checked
    NotDone     = 1  # nothing changed, or the previous files are back and verified
    Incomplete  = 3  # files or registration are missing, changed, or half updated
    NotVisible  = 4  # files are verified, but the tray icon is not confirmed on the desktop
    OpenEditors = 5  # nothing changed: unsaved edits or a capture in progress
}

$StillpointShortcuts = @('Stillpoint.lnk', 'Stillpoint Image Editor.lnk', 'Stillpoint Settings.lnk', 'Restart Stillpoint.lnk')

# ---------------------------------------------------------------- paths

function Get-StillpointCanonicalPaths {
    <#
    .DESCRIPTION
        -IsolatedRoot keeps files, shortcuts, and registry values away from the real
        installation. Tests use it; nothing is started or stopped outside that folder.
    #>
    param([string]$InstallDir = '', [string]$IsolatedRoot = '')
    $isolatedId = ''
    $local = $env:LOCALAPPDATA
    $startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Stillpoint'
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $uninstall = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Stillpoint'
    if ($IsolatedRoot) {
        $IsolatedRoot = [IO.Path]::GetFullPath($IsolatedRoot).TrimEnd('\')
        $local = Join-Path $IsolatedRoot 'Local'
        $startMenu = Join-Path $IsolatedRoot 'StartMenu\Stillpoint'
        # A key made from the full path: two folders with the same name must not share it.
        $sha = [Security.Cryptography.SHA256]::Create()
        $isolatedId = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($IsolatedRoot.ToLowerInvariant())), 0, 8) -replace '-', ''
        $sha.Dispose()
        $registry = "HKCU:\Software\StillpointIsolated\$isolatedId"
        $run = "$registry\Run"
        $uninstall = "$registry\Uninstall\Stillpoint"
        $InstallDir = ''
    }
    if ([string]::IsNullOrWhiteSpace($InstallDir)) { $InstallDir = Join-Path $local 'Programs\Stillpoint' }
    $InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
    # Next to the installation, not inside it, so that losing one does not lose the other.
    $backups = Join-Path (Split-Path -Parent $InstallDir) 'StillpointBackups'
    $userData = Join-Path $local 'Stillpoint'
    return [PSCustomObject]@{
        InstallDir       = $InstallDir
        ToolsDir         = Join-Path $InstallDir 'tools'
        BackupsDir       = $backups
        LegacyBackupsDir = Join-Path $InstallDir 'backups'
        JournalPath      = Join-Path $backups 'pending-update.json'
        ManifestPath     = Join-Path $InstallDir 'install-manifest.json'
        UserDataDir      = $userData
        ConfigPath       = Join-Path $userData 'config.toml'
        CapturesDir      = Join-Path $userData 'captures'
        RuntimeStatus    = Join-Path $userData 'runtime_status.json'
        StartMenuDir     = $startMenu
        RunRegPath       = $run
        RunRegName       = 'Stillpoint'
        UninstallRegPath = $uninstall
        IsolatedRoot     = $IsolatedRoot
        IsolatedId       = $isolatedId
    }
}

function Enter-StillpointDeployment {
    <# One deployment at a time. Returns a mutex to pass to Exit-StillpointDeployment. #>
    param([Parameter(Mandatory = $true)]$Paths)
    $name = 'Local\Stillpoint.Deployment'
    if ($Paths.IsolatedId) { $name += '.' + $Paths.IsolatedId }
    $mutex = New-Object Threading.Mutex($false, $name)
    try { $mine = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $mine = $true }
    if (-not $mine) {
        $mutex.Dispose()
        throw 'Another Stillpoint install, rollback, uninstall, or deployment is running. Try again when it has finished.'
    }
    return $mutex
}

function Exit-StillpointDeployment($Mutex) {
    if ($Mutex) { try { $Mutex.ReleaseMutex() } catch { }; $Mutex.Dispose() }
}

# ---------------------------------------------------------------- small file helpers

function Get-StillpointFileHash([string]$Path) {
    # .NET rather than Get-FileHash: Windows PowerShell started from PowerShell 7 inherits a
    # module path under which Get-FileHash can be missing.
    $stream = [IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite, Delete')
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '').ToLowerInvariant() }
    finally { $sha.Dispose(); $stream.Dispose() }
}

function Write-StillpointJson([string]$Path, $Value) {
    # Written aside and renamed, so a reader or a crash never leaves half a file.
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $tmp = "$Path.tmp"
    [IO.File]::WriteAllText($tmp, (($Value | ConvertTo-Json -Depth 6) + "`r`n"), (New-Object Text.UTF8Encoding($false)))
    Move-Item -LiteralPath $tmp -Destination $Path -Force
}

function Read-StillpointJson([string]$Path) {
    <# The parsed file, or $null if it is absent or unreadable. #>
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    try { return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json) } catch { return $null }
}

function Get-StillpointField($Object, [string]$Name) {
    <# Optional JSON field. Strict mode makes a plain read of a missing one an error. #>
    if ($null -eq $Object) { return $null }
    $p = $Object.PSObject.Properties[$Name]
    if ($p) { return $p.Value }
    return $null
}

# ---------------------------------------------------------------- integrity records

function Test-StillpointRelativeName([string]$Name) {
    return ($Name -and -not [IO.Path]::IsPathRooted($Name) -and $Name -notmatch '(^|[\\/])\.\.([\\/]|$)' -and $Name -notmatch ':')
}

function New-StillpointFileRecord([string]$Path, [string]$Name) {
    return [PSCustomObject]@{ name = $Name; sha256 = Get-StillpointFileHash $Path; size = (Get-Item -LiteralPath $Path).Length }
}

function Test-StillpointFileRecords {
    <# Compares files with their records. Returns one line per problem; nothing if all match. #>
    param([Parameter(Mandatory = $true)][string]$Dir, [Parameter(Mandatory = $true)][AllowEmptyCollection()][object[]]$Records)
    foreach ($r in $Records) {
        if (-not (Test-StillpointRelativeName $r.name)) { "unsafe file name in the record: $($r.name)"; continue }
        $path = Join-Path $Dir $r.name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { "missing: $($r.name)"; continue }
        try { $hash = Get-StillpointFileHash $path } catch { "unreadable: $($r.name)"; continue }
        if ($hash -ne $r.sha256) { "changed: $($r.name)" }
    }
}

function Assert-StillpointRelease {
    <#
    .SYNOPSIS
        Checks an unpacked package against its release-manifest.json and returns the manifest.
    .DESCRIPTION
        Finds damaged, missing, swapped, and added files. It does not prove who made the package:
        nothing is signed, and whoever can change the files can change the manifest. Compare the
        zip with SHA256SUMS.txt from a trusted place for that.
    #>
    param([Parameter(Mandatory = $true)][string]$Dir)
    $manifest = Read-StillpointJson (Join-Path $Dir 'release-manifest.json')
    if (-not $manifest) { throw "This package has no readable release-manifest.json, so its files cannot be checked: $Dir" }
    $records = @(Get-StillpointField $manifest 'files' | Where-Object { $_ })
    foreach ($need in 'stillpoint.exe', 'stillpoint-settings.exe', 'tools\install.ps1', 'tools\stillpoint-common.ps1') {
        if (@($records | Where-Object { $_.name -eq $need }).Count -ne 1) { throw "release-manifest.json does not list $need." }
    }
    $problems = @(Test-StillpointFileRecords -Dir $Dir -Records $records)
    $known = @($records | ForEach-Object { $_.name }) + 'release-manifest.json'
    foreach ($f in Get-ChildItem -LiteralPath $Dir -Recurse -File) {
        $name = $f.FullName.Substring($Dir.TrimEnd('\').Length + 1)
        if ($known -notcontains $name -and $f.Extension -in '.exe', '.dll', '.com', '.ps1', '.psm1', '.psd1', '.cmd', '.bat') { $problems += "not part of the package: $name" }
    }
    if ($problems.Count -gt 0) { throw "The package is damaged or was changed. Unpack it again. $($problems -join '; ')" }
    return $manifest
}

# ---------------------------------------------------------------- processes and open work

function Get-StillpointChannel([string]$Path) {
    <# '' for an ordinary build, the channel of a test build, $null for any other program. #>
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    $v = (Get-Item -LiteralPath $Path).VersionInfo
    if ($v.InternalName -notin 'stillpoint', 'stillpoint-settings') { return $null }
    if ([string]$v.FileDescription -cnotmatch '^(?:Stillpoint Screenshot Utility|Stillpoint Settings)(?: \((?<channel>[^()]+)\))?$') { return $null }
    return [string]$Matches['channel']
}

function Test-StillpointProgram([string]$Path, [string]$Channel = '') {
    <# Whether a file is one of our two programs in this channel, by its embedded version information. #>
    if (-not $Path) { return $false }
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        # Still running from a file that has disappeared.
        return -not $Channel -and $Path.StartsWith((Get-StillpointCanonicalPaths).InstallDir + '\', [StringComparison]::OrdinalIgnoreCase)
    }
    $found = Get-StillpointChannel $Path
    return $null -ne $found -and $found -eq $Channel
}

function Get-StillpointRunningProcesses {
    <#
    .SYNOPSIS
        Running Stillpoint processes with their role: Tray, Worker, Editor, Settings, or Other.
        The name alone is not enough: other products also ship a Stillpoint.exe.
    .PARAMETER Former
        Lists Aetherlight, the name of this program before 0.4, instead.
    .PARAMETER Channel
        Lists the test build of this channel instead. The two never appear in one list, so
        nothing that stops one can stop the other.
    #>
    param([string]$Under = '', [switch]$Former, [string]$Channel = '')
    $name = if ($Former) { 'aetherlight' } else { 'stillpoint' }
    $all = @(Get-CimInstance Win32_Process -Filter "Name='$name.exe' OR Name='$name-settings.exe'" -ErrorAction SilentlyContinue)
    return @(foreach ($p in $all) {
        $path = [string]$p.ExecutablePath
        if (-not $Former -and -not (Test-StillpointProgram $path $Channel)) { continue }
        if ($Under -and -not $path.StartsWith($Under.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { continue }
        $cmd = [string]$p.CommandLine
        $role = if ($p.Name -like '*-settings.exe') { 'Settings' }
            elseif ($cmd -match '\s--worker\b') { 'Worker' }
            elseif ($cmd -match '\s--editor\b') { 'Editor' }
            elseif ($cmd -match '\s--(?!portable\b)') { 'Other' }
            else { 'Tray' }
        [PSCustomObject]@{
            Id = [int]$p.ProcessId; Role = $role; Path = $path
            ParentId = [int]$p.ParentProcessId; SessionId = [int]$p.SessionId
        }
    })
}

function Get-StillpointOpenWork {
    <#
    .SYNOPSIS
        Decides from the running processes and a desktop report whether updating now is safe.
    .DESCRIPTION
        An editor counts as safe only if the report says its edits are saved. No report, an old
        report format, or an editor missing from it all count as unknown.
    #>
    param([AllowEmptyCollection()][object[]]$Processes = @(), $Report = $null)
    $listed = Get-StillpointField $Report 'editors'
    $editors = @(foreach ($p in @($Processes | Where-Object { $_.Role -eq 'Editor' })) {
        $windows = @(if ($null -ne $listed) { @($listed) | Where-Object { [int]$_.pid -eq $p.Id } })
        $state = if ($windows.Count -eq 0) { 'unknown' }
            elseif (@($windows | Where-Object { $_.unsaved }).Count -gt 0) { 'unsaved' }
            else { 'saved' }
        [PSCustomObject]@{ Id = $p.Id; State = $state }
    })
    $capturing = [bool](Get-StillpointField $Report 'capturing')
    return [PSCustomObject]@{
        Editors   = $editors
        Capturing = $capturing
        Safe      = (-not $capturing -and @($editors | Where-Object { $_.State -ne 'saved' }).Count -eq 0)
    }
}

function Confirm-StillpointNoUnsavedWork {
    <#
    .SYNOPSIS
        $true if a deployment may continue. Otherwise says what to save. Never closes an editor.
    .PARAMETER ProbeExe
        A build whose --health lists editors. It runs on the user's desktop, because windows
        cannot be seen from another one.
    .PARAMETER Former
        Asks about Aetherlight instead. ProbeExe must then be an Aetherlight build.
    #>
    param([Parameter(Mandatory = $true)]$Paths, [Parameter(Mandatory = $true)][string]$ProbeExe, [switch]$Continue, [switch]$Former, [string]$Channel = '')
    $running = @(Get-StillpointRunningProcesses -Under $Paths.IsolatedRoot -Former:$Former -Channel $Channel)
    if (@($running | Where-Object { $_.Role -in 'Editor', 'Worker' }).Count -eq 0) { return $true }
    $report = $null
    try { $report = Get-UserDesktopReport -FilePath $ProbeExe -Switch '--health' } catch { Write-Host "Could not look at the desktop: $($_.Exception.Message)" }
    $work = Get-StillpointOpenWork -Processes $running -Report $report
    foreach ($e in $work.Editors) {
        $text = @{ saved = 'no unsaved edits'; unsaved = 'UNSAVED EDITS'; unknown = 'may have unsaved edits (could not check)' }[$e.State]
        Write-Host ("EDITOR   : Image Editor window, PID {0}: {1}" -f $e.Id, $text)
    }
    if ($work.Capturing) { Write-Host 'EDITOR   : a capture is in progress' }
    if ($work.Safe) { return $true }
    if ($Continue) {
        Write-Host 'EDITOR   : continuing as asked (-ContinueWithUnsavedEdits). Editor windows stay open.'
        return $true
    }
    Write-Host 'Nothing was changed. Save or close the Image Editor, finish any capture, and run this again.' -ForegroundColor Yellow
    return $false
}

function Stop-StillpointInstances {
    <#
    .SYNOPSIS
        Stops the tray host, its worker, and Settings. Image Editor windows are never closed.
        -Reason is written to the program's lifecycle record; versions before 0.5 ignore it.
        -Under is for tests and stops their copies without asking: "--quit" on the user's desktop
        would reach the Stillpoint that somebody uses.
    #>
    [CmdletBinding()]
    param([string]$Under = '', [int]$GracefulWaitMs = 4000, [int]$ForceWaitMs = 6000, [switch]$Former, [string]$Channel = '',
        [ValidateSet('', 'update', 'restart', 'rollback', 'uninstall', 'deploy')][string]$Reason = '')

    $stoppable = { @(Get-StillpointRunningProcesses -Under $Under -Former:$Former -Channel $Channel | Where-Object { $_.Role -ne 'Editor' }) }
    $running = @(& $stoppable)
    if ($running.Count -eq 0) {
        if (-not $Former) { Write-Host 'No previous Stillpoint tray host running.' }
        return
    }

    # Ask from the user's desktop: windows cannot be messaged from another desktop, and a
    # forced stop leaves a ghost tray icon and a stale runtime_status.json behind.
    $tray = $running | Where-Object { $_.Role -eq 'Tray' } | Select-Object -First 1
    if ($tray -and $tray.Path -and -not $Under) {
        try {
            Start-OnUserDesktop -FilePath $tray.Path -Arguments "--quit$(if ($Reason) { " --reason $Reason" })"
            Write-Host "Asked the tray host (PID $($tray.Id)) to exit."
        } catch {
            Write-Host "Could not ask the tray host to exit: $($_.Exception.Message)"
        }
        $deadline = (Get-Date).AddMilliseconds($GracefulWaitMs)
        while ((Get-Date) -lt $deadline -and (Get-Process -Id $tray.Id -ErrorAction SilentlyContinue)) {
            Start-Sleep -Milliseconds 100
        }
    }

    foreach ($p in @(& $stoppable)) {
        Write-Host ("Stopping PID {0} ({1}) -> {2}" -f $p.Id, $p.Role, $p.Path)
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
    $deadline = (Get-Date).AddMilliseconds($ForceWaitMs)
    while (@(& $stoppable).Count -gt 0) {
        if ((Get-Date) -ge $deadline) {
            throw "Could not stop Stillpoint process(es): $((@(& $stoppable) | ForEach-Object { $_.Id }) -join ', ')"
        }
        Start-Sleep -Milliseconds 150
    }
}

# ---------------------------------------------------------------- replacing files

function Get-StillpointLeftovers([string]$InstallDir) {
    <# Files that an earlier update moved aside (.old) or never moved into place (.new). #>
    foreach ($dir in $InstallDir, (Join-Path $InstallDir 'tools')) {
        if (-not (Test-Path -LiteralPath $dir)) { continue }
        Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Name -match '\.[0-9a-f]{8}\.(old|new)$' -or $_.Name -match '\.(exe|ps1|psm1)\.new$' }
    }
}

function Remove-StillpointLeftovers {
    <# Deletes leftovers and returns the names of those still in use. #>
    param([Parameter(Mandatory = $true)][string]$InstallDir)
    foreach ($f in @(Get-StillpointLeftovers $InstallDir)) {
        $name = $f.FullName.Substring($InstallDir.Length + 1)
        try { Remove-Item -LiteralPath $f.FullName -Force -ErrorAction Stop; Write-Host "LEFTOVER : removed $name" }
        catch { $name }
    }
}

function Write-StillpointLeftovers([AllowEmptyCollection()][string[]]$Names) {
    foreach ($n in $Names) {
        Write-Host "LEFTOVER : $n is still in use, probably by an open Image Editor. The next update removes it once that window is closed." -ForegroundColor Yellow
    }
}

function Test-StillpointDestinations {
    <#
    .SYNOPSIS
        Finds files that Windows will not let us create, before anything is changed.
    .DESCRIPTION
        Security software can keep refusing a path after it has cleaned it. Only absent files are
        tried, with an empty file that is deleted at once. Refusals are reported, not worked around.
    #>
    param([Parameter(Mandatory = $true)][string]$Dir, [Parameter(Mandatory = $true)][string[]]$Names)
    foreach ($name in $Names) {
        $path = Join-Path $Dir $name
        $parent = Split-Path -Parent $path
        if (Test-Path -LiteralPath $path) { continue }
        # Folders that are missing now, deepest first, to leave none of them behind.
        $created = @(for ($d = $parent; $d -and -not (Test-Path -LiteralPath $d); $d = Split-Path -Parent $d) { $d })
        try {
            if ($created.Count -gt 0) { New-Item -ItemType Directory -Path $parent -Force -ErrorAction Stop | Out-Null }
            [IO.File]::Open($path, 'CreateNew', 'Write').Dispose()
            [IO.File]::Delete($path)
        } catch { $path }
        foreach ($d in $created) { try { [IO.Directory]::Delete($d) } catch { } }
    }
}

function New-StillpointFailure([string]$Message, [ValidateSet('restored', 'incomplete')][string]$State) {
    $e = New-Object InvalidOperationException($Message)
    $e.Data['StillpointState'] = $State
    return $e
}

function Install-StillpointFiles {
    <#
    .SYNOPSIS
        Replaces a set of files as one step: all of them, or none.
    .DESCRIPTION
        Every file is first copied next to its target and checked against its record. Then the old
        files are renamed aside and the new ones renamed into place. Windows allows renaming a
        running program, so an open Image Editor keeps working from the renamed file.
        If anything fails, the old files are renamed back and checked. The error's
        Data['StillpointState'] says whether that worked: 'restored' or 'incomplete'.
        The renamed old files stay until Remove-StillpointLeftovers is called.
    .PARAMETER Files
        Records with name, sha256, and source (full path of the file to install).
    #>
    param([Parameter(Mandatory = $true)][string]$InstallDir, [Parameter(Mandatory = $true)][object[]]$Files)

    $staged = @(); $done = @()
    try {
        foreach ($f in $Files) {
            if (-not (Test-StillpointRelativeName $f.name)) { throw "Unsafe file name: $($f.name)" }
            $target = Join-Path $InstallDir $f.name
            $parent = Split-Path -Parent $target
            if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
            $id = [guid]::NewGuid().ToString('N').Substring(0, 8)
            $step = [PSCustomObject]@{ Name = $f.name; Target = $target; New = "$target.$id.new"; Old = "$target.$id.old"; Hash = $f.sha256; OldHash = $null; Moved = $false; Placed = $false }
            $staged += $step
            Copy-Item -LiteralPath $f.source -Destination $step.New -Force -ErrorAction Stop
            if ((Get-StillpointFileHash $step.New) -ne $f.sha256) { throw "The copy of $($f.name) does not match its source." }
            if (Test-Path -LiteralPath $target) { $step.OldHash = Get-StillpointFileHash $target }
        }
        foreach ($step in $staged) {
            $done += $step
            if ($null -ne $step.OldHash) { Move-Item -LiteralPath $step.Target -Destination $step.Old -ErrorAction Stop; $step.Moved = $true }
            Move-Item -LiteralPath $step.New -Destination $step.Target -ErrorAction Stop; $step.Placed = $true
        }
        $problems = @(Test-StillpointFileRecords -Dir $InstallDir -Records $Files)
        if ($problems.Count -gt 0) { throw "The installed files do not match: $($problems -join '; ')" }
    } catch {
        $cause = $_.Exception.Message
        $broken = @()
        foreach ($step in $done) {
            try {
                if ($step.Placed -and (Test-Path -LiteralPath $step.Target)) { Remove-Item -LiteralPath $step.Target -Force -ErrorAction Stop }
                if ($step.Moved) { Move-Item -LiteralPath $step.Old -Destination $step.Target -ErrorAction Stop }
                if ($null -ne $step.OldHash -and (Get-StillpointFileHash $step.Target) -ne $step.OldHash) { throw 'content differs' }
            } catch { $broken += "$($step.Name) ($($_.Exception.Message))" }
        }
        foreach ($step in $staged) { Remove-Item -LiteralPath $step.New -Force -ErrorAction SilentlyContinue }
        if ($broken.Count -gt 0) { throw (New-StillpointFailure "$cause Could not put back: $($broken -join '; ')" 'incomplete') }
        throw (New-StillpointFailure $cause 'restored')
    }
}

# ---------------------------------------------------------------- state, journal, backups

function Get-StillpointInstallState {
    <#
    .SYNOPSIS
        What is really in the install folder: absent, verified, unrecorded (installed by a version
        that kept no hashes), changed, or incomplete.
    #>
    param([Parameter(Mandatory = $true)]$Paths)
    $manifest = Read-StillpointJson $Paths.ManifestPath
    $exes = @('stillpoint.exe', 'stillpoint-settings.exe' | Where-Object { Test-Path -LiteralPath (Join-Path $Paths.InstallDir $_) -PathType Leaf })
    $records = @(Get-StillpointField $manifest 'files' | Where-Object { $_ })
    $problems = @()
    if ($records.Count -gt 0) { $problems = @(Test-StillpointFileRecords -Dir $Paths.InstallDir -Records $records) }
    elseif ($exes.Count -gt 0 -or $manifest) {
        $problems = @('stillpoint.exe', 'stillpoint-settings.exe' | Where-Object { $exes -notcontains $_ } | ForEach-Object { "missing: $_" })
    }
    $state = if ($exes.Count -eq 0 -and -not $manifest) { 'absent' }
        elseif (@($problems | Where-Object { $_ -notlike 'changed:*' }).Count -gt 0) { 'incomplete' }
        elseif ($problems.Count -gt 0) { 'changed' }
        elseif ($records.Count -gt 0) { 'verified' }
        else { 'unrecorded' }
    $version = [string](Get-StillpointField $manifest 'product_version')
    if ($exes -contains 'stillpoint.exe') { $version = [string](Get-Item -LiteralPath (Join-Path $Paths.InstallDir 'stillpoint.exe')).VersionInfo.ProductVersion }
    return [PSCustomObject]@{ State = $state; Version = $version; Problems = $problems; HasBoth = ($exes.Count -eq 2); Manifest = $manifest }
}

function Write-StillpointPendingUpdate($Journal) {
    if (-not $Journal) { return }
    Write-Host ("RECOVERY : a previous {0} to {1} did not finish (stopped while {2})." -f $Journal.operation, $Journal.to_version, ($Journal.phase -replace '-', ' ')) -ForegroundColor Yellow
    if ($Journal.backup) { Write-Host "RECOVERY : the version before it is saved as $($Journal.backup)" }
}

function Set-StillpointJournal($Paths, [string]$Operation, [string]$Phase, [string]$From, [string]$To, [string]$Backup) {
    Write-StillpointJson $Paths.JournalPath ([ordered]@{
        operation = $Operation; phase = $Phase; from_version = $From; to_version = $To
        backup = $Backup; written_at = (Get-Date).ToString('o')
    })
}

function Get-StillpointBackups {
    <# Backups with both programs, newest first. Old versions kept theirs inside the install folder. #>
    param([Parameter(Mandatory = $true)]$Paths)
    $found = foreach ($root in $Paths.BackupsDir, $Paths.LegacyBackupsDir) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        foreach ($dir in Get-ChildItem -LiteralPath $root -Directory) {
            $app = Join-Path $dir.FullName 'stillpoint.exe'
            $manifest = Read-StillpointJson (Join-Path $dir.FullName 'backup-manifest.json')
            if ($dir.Name -like '*.partial') { continue }
            if (-not $manifest -and -not ((Test-Path -LiteralPath $app) -and (Test-Path -LiteralPath (Join-Path $dir.FullName 'stillpoint-settings.exe')))) { continue }
            [PSCustomObject]@{
                Name        = $dir.Name
                Path        = $dir.FullName
                Version     = if ($manifest) { $manifest.product_version } else { (Get-Item -LiteralPath $app).VersionInfo.ProductVersion }
                MadeBy      = if ($manifest) { $manifest.made_by } else { 'update' }
                SourceState = if ($manifest) { $manifest.source_state } else { 'unrecorded' }
                Records     = @(if ($manifest) { $manifest.files })
            }
        }
    }
    return @($found | Sort-Object Name -Descending)
}

function Test-StillpointBackup($Backup) {
    <# One line per problem; nothing if the backup can be used. #>
    if ($Backup.Records.Count -gt 0) { return @(Test-StillpointFileRecords -Dir $Backup.Path -Records $Backup.Records) }
    try { $null = Test-StillpointBinaries -BinDir $Backup.Path } catch { return @($_.Exception.Message) }
}

function New-StillpointBackup {
    <#
    .SYNOPSIS
        Saves the two installed programs and returns the backup's name. Reuses an identical one.
    #>
    param([Parameter(Mandatory = $true)]$Paths, [Parameter(Mandatory = $true)]$State, [ValidateSet('update', 'rollback')][string]$MadeBy = 'update')
    $records = @('stillpoint.exe', 'stillpoint-settings.exe' | ForEach-Object { New-StillpointFileRecord (Join-Path $Paths.InstallDir $_) $_ })
    $wanted = ($records | ForEach-Object { $_.sha256 }) -join ' '
    foreach ($b in Get-StillpointBackups $Paths) {
        if ($b.Records.Count -eq 0 -or (($b.Records | ForEach-Object { $_.sha256 }) -join ' ') -ne $wanted) { continue }
        # An undone version that is being replaced by an update becomes a normal backup only if copied again.
        if ($MadeBy -eq 'update' -and $b.MadeBy -ne 'update') { continue }
        if (@(Test-StillpointBackup $b).Count -eq 0) { Write-Host "BACKUP   : $($State.Version) is already saved as $($b.Name)"; return $b.Name }
    }
    $name = '{0}_{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), ($State.Version -replace '[^A-Za-z0-9._+-]', '_')
    $final = Join-Path $Paths.BackupsDir $name
    if (Test-Path -LiteralPath $final) { throw "The backup folder already exists: $final" }
    $partial = "$final.partial"
    New-Item -ItemType Directory -Path $partial -Force | Out-Null
    foreach ($r in $records) { Copy-Item -LiteralPath (Join-Path $Paths.InstallDir $r.name) -Destination (Join-Path $partial $r.name) -ErrorAction Stop }
    Write-StillpointJson (Join-Path $partial 'backup-manifest.json') ([ordered]@{
        product_version = $State.Version; made_by = $MadeBy; made_at = (Get-Date).ToString('o')
        source_state = $State.State; install_dir = $Paths.InstallDir; files = $records
    })
    $problems = @(Test-StillpointFileRecords -Dir $partial -Records $records)
    if ($problems.Count -gt 0) { throw "The backup does not match the installed files: $($problems -join '; ')" }
    Rename-Item -LiteralPath $partial -NewName $name -ErrorAction Stop
    Write-Host "BACKUP   : $($State.Version) saved and checked in $final"
    return $name
}

function Remove-StillpointOldBackups {
    <# Keeps the newest five and any that is still referred to. Leaves older-style backups alone. #>
    param([Parameter(Mandatory = $true)]$Paths, [string[]]$InUse = @(), [int]$Keep = 5)
    $own = @(Get-StillpointBackups $Paths | Where-Object { (Split-Path -Parent $_.Path) -eq $Paths.BackupsDir })
    foreach ($b in @($own | Select-Object -Skip $Keep | Where-Object { $InUse -notcontains $_.Name })) {
        try { Remove-Item -LiteralPath $b.Path -Recurse -Force -ErrorAction Stop; Write-Host "BACKUP   : removed old backup $($b.Name)" }
        catch { Write-Host "BACKUP   : could not remove old backup $($b.Name)" -ForegroundColor Yellow }
    }
}

function Select-StillpointRollback {
    <#
    .SYNOPSIS
        The backup a plain rollback should use, or $null if there is no older version.
    .DESCRIPTION
        Repeated rollbacks go further back. They never return to a version that was itself rolled
        back; name that one explicitly to get it again.
    #>
    param([Parameter(Mandatory = $true)][AllowEmptyCollection()][object[]]$Backups, $State, $Journal)
    $candidates = @($Backups | Where-Object { $_.MadeBy -eq 'update' -and $_.SourceState -notin 'changed', 'incomplete' })
    $installed = @(Get-StillpointField $State.Manifest 'files' | Where-Object { $_ -and $_.name -eq 'stillpoint.exe' } | ForEach-Object { $_.sha256 })
    $from = [string](Get-StillpointField $State.Manifest 'restored_from')
    if ($from) { $candidates = @($candidates | Where-Object { [string]::CompareOrdinal($_.Name, $from) -lt 0 }) }
    if (-not $Journal -and $State.State -ne 'incomplete') {
        $candidates = @($candidates | Where-Object {
            if ($_.Records.Count -gt 0 -and $installed.Count -gt 0) { @($_.Records | Where-Object { $_.name -eq 'stillpoint.exe' })[0].sha256 -ne $installed[0] }
            else { $_.Version -ne $State.Version }
        })
    }
    # The version directly before this one, if recorded; otherwise the newest.
    $previous = if ($Journal) { [string]$Journal.backup } else { [string](Get-StillpointField $State.Manifest 'previous_backup') }
    if ($previous) { $previous = Split-Path -Leaf $previous }
    foreach ($b in @($candidates | Where-Object { $_.Name -eq $previous }) + @($candidates | Where-Object { $_.Name -ne $previous })) {
        $problems = @(Test-StillpointBackup $b)
        if ($problems.Count -eq 0) { return $b }
        Write-Host "BACKUP   : skipping $($b.Name), which is damaged ($($problems -join '; '))" -ForegroundColor Yellow
    }
    return $null
}

# ---------------------------------------------------------------- registration

function Get-StillpointRegistryValue([string]$Key, [string]$Name) {
    $item = Get-Item -LiteralPath $Key -ErrorAction SilentlyContinue
    if ($item) { return $item.GetValue($Name) }
    return $null
}

function Test-StillpointRegistration {
    <# Compares shortcuts and registry values with the installation. One line per problem. #>
    param([Parameter(Mandatory = $true)]$Paths, [string]$Version)
    $app = Join-Path $Paths.InstallDir 'stillpoint.exe'
    $shell = New-Object -ComObject WScript.Shell
    # The names are also in $StillpointShortcuts.
    $targets = @{ 'Stillpoint' = $app; 'Stillpoint Image Editor' = $app; 'Stillpoint Settings' = (Join-Path $Paths.InstallDir 'stillpoint-settings.exe'); 'Restart Stillpoint' = $null }
    foreach ($name in $targets.Keys | Sort-Object) {
        $link = Join-Path $Paths.StartMenuDir "$name.lnk"
        if (-not (Test-Path -LiteralPath $link)) { "Start menu shortcut is missing: $name"; continue }
        if ($targets[$name] -and $shell.CreateShortcut($link).TargetPath -ne $targets[$name]) { "Start menu shortcut points elsewhere: $name" }
    }
    $shown = Get-StillpointRegistryValue $Paths.UninstallRegPath 'DisplayVersion'
    if (-not $shown) { 'the Installed Apps entry is missing' }
    elseif ($shown -ne $Version) { "Installed Apps shows $shown instead of $Version" }
    $run = [string](Get-StillpointRegistryValue $Paths.RunRegPath $Paths.RunRegName)
    if ($run) {
        $exe = $run.Trim().Trim('"')
        if ($exe -ne $app) { "Windows Startup points elsewhere: $exe" }
        elseif (-not (Test-Path -LiteralPath $app)) { "Windows Startup points to a missing file: $exe" }
    }
}

# ---------------------------------------------------------------- Aetherlight, the name before 0.4

function Get-FormerPaths {
    <#
    .SYNOPSIS
        Where Aetherlight keeps its files, and where its registration is set aside.
    .DESCRIPTION
        Aetherlight stays installed after the change to Stillpoint, so that going back stays
        possible. Only its shortcuts and Windows Startup entry are set aside, because two
        programs would compete for the same hotkeys. It can be removed under Installed Apps.
    #>
    param([Parameter(Mandatory = $true)]$Paths)
    $local = $env:LOCALAPPDATA
    $startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Aetherlight'
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $uninstall = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Aetherlight'
    if ($Paths.IsolatedRoot) {
        $local = Join-Path $Paths.IsolatedRoot 'Local'
        $startMenu = Join-Path $Paths.IsolatedRoot 'StartMenu\Aetherlight'
        $run = "HKCU:\Software\AetherlightIsolated\$($Paths.IsolatedId)\Run"
        $uninstall = "HKCU:\Software\AetherlightIsolated\$($Paths.IsolatedId)\Uninstall\Aetherlight"
    }
    $dir = Join-Path $local 'Programs\Aetherlight'
    # A config.toml beside the program came first in every Aetherlight version.
    $data = if (Test-Path -LiteralPath (Join-Path $dir 'config.toml')) { $dir } else { Join-Path $local 'Aetherlight' }
    return [PSCustomObject]@{
        InstallDir = $dir; App = Join-Path $dir 'aetherlight.exe'; ManifestPath = Join-Path $dir 'install-manifest.json'
        DataDir = $data; StartMenuDir = $startMenu; RunRegPath = $run; RunRegName = 'Aetherlight'; UninstallRegPath = $uninstall
        RecordPath = Join-Path $Paths.BackupsDir 'former-aetherlight.json'; ShortcutsDir = Join-Path $Paths.BackupsDir 'former-aetherlight-shortcuts'
    }
}

function Get-FormerVersion($Former) {
    if (Test-Path -LiteralPath $Former.App -PathType Leaf) { return [string](Get-Item -LiteralPath $Former.App).VersionInfo.ProductVersion }
    return ''
}

function Copy-FormerUserData {
    <#
    .SYNOPSIS
        Copies Aetherlight's settings and captures, unless Stillpoint already has settings.
    .DESCRIPTION
        The originals stay as they are. Every copy is compared with its original. config.toml is
        copied last, so that a run that was interrupted is repeated. A save folder somewhere
        else keeps being used and is not copied.
    #>
    param([Parameter(Mandatory = $true)]$Paths, [Parameter(Mandatory = $true)]$Former)
    $config = Join-Path $Former.DataDir 'config.toml'
    if (Test-Path -LiteralPath $Paths.ConfigPath) {
        if (Test-Path -LiteralPath $config) { Write-Host 'KEPT     : Stillpoint already has settings, so nothing was copied from Aetherlight' }
        return
    }
    $folders = @('captures', 'cache')
    if (Test-Path -LiteralPath $config -PathType Leaf) {
        # A relative save folder is relative to the settings, so it has to move along with them.
        $m = [regex]::Match([IO.File]::ReadAllText($config), '(?m)^\s*save_directory\s*=\s*(?:''([^'']*)''|"([^"]*)")')
        $save = if ($m.Groups[1].Success) { $m.Groups[1].Value } else { $m.Groups[2].Value -replace '\\\\', '\' }
        $save = $save.Trim().Replace('/', '\').TrimEnd('\')
        if ((Test-StillpointRelativeName $save) -and $folders -notcontains $save) { $folders += $save }
    }
    $copied = 0
    $copy = {
        param([string]$From, [string]$To)
        $hash = Get-StillpointFileHash $From
        if (Test-Path -LiteralPath $To) {
            if ((Get-StillpointFileHash $To) -ne $hash) { throw "$To already exists with other content. Nothing was overwritten." }
            return
        }
        $dir = Split-Path -Parent $To
        if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
        $tmp = "$To.copying"
        Copy-Item -LiteralPath $From -Destination $tmp -Force -ErrorAction Stop
        if ((Get-StillpointFileHash $tmp) -ne $hash) { throw "The copy of $From does not match." }
        Move-Item -LiteralPath $tmp -Destination $To -ErrorAction Stop
    }
    foreach ($folder in $folders) {
        $from = Join-Path $Former.DataDir $folder
        if (-not (Test-Path -LiteralPath $from -PathType Container)) { continue }
        $base = (Get-Item -LiteralPath $from).FullName.TrimEnd('\')
        foreach ($f in @(Get-ChildItem -LiteralPath $base -Recurse -File -Force)) {
            & $copy $f.FullName (Join-Path (Join-Path $Paths.UserDataDir $folder) $f.FullName.Substring($base.Length + 1))
            $copied++
        }
    }
    $hasConfig = Test-Path -LiteralPath $config -PathType Leaf
    if ($hasConfig) { & $copy $config $Paths.ConfigPath }
    if ($hasConfig -or $copied -gt 0) {
        Write-Host "MIGRATED : $(if ($hasConfig) { 'settings and ' })$copied captured files copied to $($Paths.UserDataDir)"
        Write-Host "MIGRATED : the originals stay in $($Former.DataDir)"
    }
}

function Save-FormerRegistration {
    <# Sets Aetherlight's shortcuts and Windows Startup entry aside. The record is written first. #>
    param([Parameter(Mandatory = $true)]$Former)
    $startup = [string](Get-StillpointRegistryValue $Former.RunRegPath $Former.RunRegName)
    $hasLinks = Test-Path -LiteralPath $Former.StartMenuDir -PathType Container
    if (-not $startup -and -not $hasLinks) { return }
    $old = Read-StillpointJson $Former.RecordPath
    if (-not $startup) { $startup = [string](Get-StillpointField $old 'startup') }
    Write-StillpointJson $Former.RecordPath ([ordered]@{ version = Get-FormerVersion $Former; install_dir = $Former.InstallDir; startup = $startup; set_aside_at = (Get-Date).ToString('o') })
    if ($hasLinks) {
        if (-not (Test-Path -LiteralPath $Former.ShortcutsDir)) { New-Item -ItemType Directory -Path $Former.ShortcutsDir -Force | Out-Null }
        foreach ($f in @(Get-ChildItem -LiteralPath $Former.StartMenuDir -File -Filter '*.lnk')) { Move-Item -LiteralPath $f.FullName -Destination $Former.ShortcutsDir -Force -ErrorAction Stop }
        if (@(Get-ChildItem -LiteralPath $Former.StartMenuDir -Force).Count -eq 0) { Remove-Item -LiteralPath $Former.StartMenuDir -Force -ErrorAction Stop }
    }
    if ($null -ne (Get-StillpointRegistryValue $Former.RunRegPath $Former.RunRegName)) { Remove-ItemProperty -LiteralPath $Former.RunRegPath -Name $Former.RunRegName -ErrorAction Stop }
    Write-Host "MIGRATED : Aetherlight's shortcuts and Windows Startup entry were set aside; its program stays installed"
}

function Test-FormerInstallation($Former) {
    <# One line per reason why going back to Aetherlight is not possible. #>
    if (-not (Test-Path -LiteralPath $Former.App -PathType Leaf)) { return @("Aetherlight is not installed in $($Former.InstallDir)") }
    $records = @(Get-StillpointField (Read-StillpointJson $Former.ManifestPath) 'files' | Where-Object { $_ })
    if ($records.Count -gt 0) { return @(Test-StillpointFileRecords -Dir $Former.InstallDir -Records $records) }
}

function Restore-FormerRegistration {
    <# Puts back what Save-FormerRegistration set aside. #>
    param([Parameter(Mandatory = $true)]$Former, [switch]$ShortcutsOnly)
    $record = Read-StillpointJson $Former.RecordPath
    if (Test-Path -LiteralPath $Former.ShortcutsDir) {
        if (-not (Test-Path -LiteralPath $Former.StartMenuDir)) { New-Item -ItemType Directory -Path $Former.StartMenuDir -Force | Out-Null }
        foreach ($f in @(Get-ChildItem -LiteralPath $Former.ShortcutsDir -File)) { Move-Item -LiteralPath $f.FullName -Destination $Former.StartMenuDir -Force -ErrorAction Stop }
        Remove-Item -LiteralPath $Former.ShortcutsDir -Force -ErrorAction Stop
    }
    $startup = [string](Get-StillpointField $record 'startup')
    if ($startup -and -not $ShortcutsOnly) {
        if (-not (Test-Path -LiteralPath $Former.RunRegPath)) { New-Item -Path $Former.RunRegPath -Force | Out-Null }
        Set-ItemProperty -LiteralPath $Former.RunRegPath -Name $Former.RunRegName -Value $startup -Type String
    }
    if ($record) { Remove-Item -LiteralPath $Former.RecordPath -Force -ErrorAction Stop }
}

# ---------------------------------------------------------------- programs, startup, shortcuts

function Get-StillpointProjectRoot {
    <# The nearest folder above this script with a Cargo.lock. #>
    $dir = $PSScriptRoot
    while ($dir -and -not (Test-Path -LiteralPath (Join-Path $dir 'Cargo.lock'))) { $dir = Split-Path -Parent $dir }
    if (-not $dir) { throw 'This script must be run from the Stillpoint repository.' }
    return $dir
}

function Get-StillpointInstalledDir([string]$InstallDir, [string]$ScriptDir) {
    <# An explicit folder, or the installation this script was copied into, or '' for the default. #>
    if ($InstallDir) { return $InstallDir }
    $parent = Split-Path -Parent $ScriptDir
    # The manifest, not stillpoint.exe: an unpacked setup package has that program too.
    if (Test-Path -LiteralPath (Join-Path $parent 'install-manifest.json')) { return $parent }
    return ''
}

function Test-StillpointBinaries {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string]$BinDir
    )

    $appExe = Join-Path $BinDir "stillpoint.exe"
    $setExe = Join-Path $BinDir "stillpoint-settings.exe"
    if (-not (Test-Path $appExe)) {
        throw "Missing binary: $appExe"
    }
    if (-not (Test-Path $setExe)) {
        throw "Missing binary: $setExe"
    }

    $appVi = (Get-Item $appExe).VersionInfo
    $setVi = (Get-Item $setExe).VersionInfo

    $appPe = $appVi.FileVersionRaw.ToString()
    $setPe = $setVi.FileVersionRaw.ToString()
    $appProd = $appVi.ProductVersion
    $setProd = $setVi.ProductVersion

    if ($appPe -eq "0.0.0.0" -or $setPe -eq "0.0.0.0") {
        throw "Embedded PE FileVersionRaw is 0.0.0.0 in $BinDir! Build versioning failed."
    }
    if ($appPe -ne $setPe -or $appProd -ne $setProd) {
        throw "Version mismatch between stillpoint.exe ($appProd / $appPe) and stillpoint-settings.exe ($setProd / $setPe)!"
    }

    $cliAppVer = (& $appExe --version 2>&1 | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($cliAppVer)) {
        throw "stillpoint.exe --version failed (exit=$LASTEXITCODE)"
    }
    $cliSetVer = (& $setExe --version 2>&1 | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($cliSetVer)) {
        throw "stillpoint-settings.exe --version failed (exit=$LASTEXITCODE)"
    }
    if (-not $cliAppVer.Contains($appProd) -or -not $cliAppVer.Contains($appPe)) {
        throw "stillpoint.exe --version ('$cliAppVer') does not match PE metadata ($appProd / $appPe)"
    }
    if (-not $cliSetVer.Contains($setProd) -or -not $cliSetVer.Contains($setPe)) {
        throw "stillpoint-settings.exe --version ('$cliSetVer') does not match PE metadata ($setProd / $setPe)"
    }

    return [PSCustomObject]@{
        AppExe         = $appExe
        SettingsExe    = $setExe
        ProductVersion = $appProd
        PeVersion      = $appPe
        FileVersion    = $appVi.FileVersion
        CliAppVersion  = $cliAppVer
        CliSetVersion  = $cliSetVer
    }
}

function Write-StillpointStaleBuildWarning {
    <# A valid binary can still be yesterday's. Compare it with the newest source file. #>
    param([Parameter(Mandatory = $true)][string]$ProjectRoot, [Parameter(Mandatory = $true)][string]$BinDir)
    $built = (Get-Item -LiteralPath (Join-Path $BinDir 'stillpoint.exe')).LastWriteTime
    $newest = Get-ChildItem -LiteralPath (Join-Path $ProjectRoot 'crates') -Recurse -File -Include '*.rs', '*.slint', '*.toml' |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($newest -and $newest.LastWriteTime -gt $built) {
        Write-Host "WARNING  : $($newest.Name) changed after this build. Run cargo build --release first to include it." -ForegroundColor Yellow
    }
}

function Get-StillpointDataDir {
    <# Same rules as AppConfig::resolve_path in crates/stillpoint-core/src/config.rs. #>
    param([Parameter(Mandatory = $true)][string]$AppDir)
    if (Test-Path -LiteralPath (Join-Path $AppDir 'config.toml')) { return $AppDir }
    if (Test-Path -LiteralPath (Join-Path $AppDir 'portable.txt')) { return (Join-Path $AppDir 'data') }
    $channel = Get-StillpointChannel (Join-Path $AppDir 'stillpoint.exe')
    return (Join-Path $env:LOCALAPPDATA $(if ($channel) { "Stillpoint-$channel" } else { 'Stillpoint' }))
}

function Start-StillpointInteractive {
    <#
    .SYNOPSIS
        Starts the tray host on the user's desktop and proves that it is visible there.
    .DESCRIPTION
        "The process is alive", "same session", and "answers a ping" were all true for a tray
        host nobody could see, because the checks ran on the same hidden desktop. The proof
        now comes from the user's desktop: `stillpoint.exe --health`, started by Explorer,
        must find the tray window, get an answer, and find the icon in the taskbar.
        Throws if that cannot be shown, after stopping the misplaced instance.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$ExePath,
        [int]$StabilityWaitMs = 2500
    )
    $exe = (Resolve-Path -LiteralPath $ExePath).ProviderPath
    $dir = Split-Path -Parent $exe
    $binaries = Test-StillpointBinaries -BinDir $dir
    $channel = [string](Get-StillpointChannel $exe)
    $shell = Get-UserShell
    if (-not $shell) { throw 'No Explorer shell is running for this user; nobody is signed in to a desktop.' }
    $hasHealth = [version]$binaries.PeVersion -ge [version]'0.3.0.0'
    $statusPath = Join-Path (Get-StillpointDataDir -AppDir $dir) 'runtime_status.json'
    $problems = @()

    foreach ($mechanism in @('Explorer', 'ScheduledTask')) {
        Remove-Item -LiteralPath $statusPath -Force -ErrorAction SilentlyContinue
        $launched = Get-Date
        try {
            Start-OnUserDesktop -FilePath $exe -Mechanism $mechanism
        } catch {
            $problems += "${mechanism}: $($_.Exception.Message)"
            continue
        }

        $tray = $null
        $deadline = (Get-Date).AddSeconds(10)
        while (-not $tray -and (Get-Date) -lt $deadline) {
            Start-Sleep -Milliseconds 200
            $tray = Get-StillpointRunningProcesses -Channel $channel | Where-Object { $_.Role -eq 'Tray' -and $_.Path -eq $exe } | Select-Object -First 1
        }
        if (-not $tray) {
            $problems += "${mechanism}: stillpoint.exe did not start or exited at once"
            continue
        }
        Start-Sleep -Milliseconds $StabilityWaitMs

        $found = @()
        $report = $null
        if (-not (Get-Process -Id $tray.Id -ErrorAction SilentlyContinue)) { $found += "PID $($tray.Id) exited" }
        if ($tray.SessionId -ne $shell.SessionId) { $found += "runs in session $($tray.SessionId), not $($shell.SessionId)" }
        if ($hasHealth) {
            # The taskbar may accept the icon a moment late, so ask again before giving up.
            foreach ($attempt in 1..4) {
                $report = Get-UserDesktopReport -FilePath $exe -Switch '--health' -Mechanism $mechanism
                if ($report -and $report.healthy) { break }
                Start-Sleep -Milliseconds 1000
            }
            if (-not $report) { $found += "no health report from the user's desktop" }
            elseif (-not $report.healthy) { $found += "not visible or not responding on the user's desktop: $($report | ConvertTo-Json -Compress)" }
            elseif ([int]$report.tray_pid -ne $tray.Id) { $found += "the visible tray host is PID $($report.tray_pid), not $($tray.Id)" }
        } elseif ($mechanism -eq 'Explorer' -and $tray.ParentId -ne $shell.ProcessId) {
            # Versions before 0.3 have no --health. A child of Explorer is on Explorer's desktop.
            $found += "parent is PID $($tray.ParentId), not Explorer"
        }
        $status = $null
        if (Test-Path -LiteralPath $statusPath) { $status = Get-Content -LiteralPath $statusPath -Raw -Encoding UTF8 | ConvertFrom-Json }
        if (-not $status) { $found += "no $statusPath" }
        elseif ([int]$status.tray_pid -ne $tray.Id -or $status.version -ne $binaries.ProductVersion) {
            $found += "runtime_status.json names PID $($status.tray_pid) version $($status.version)"
        }
        $crash = Get-WinEvent -FilterHashtable @{ LogName = 'Application'; Id = 1000, 1001; StartTime = $launched } -ErrorAction SilentlyContinue |
            Where-Object { $_.Message -match 'stillpoint\.exe' } | Select-Object -First 1
        if ($crash) { $found += "Windows logged a crash (event $($crash.Id))" }

        if ($found.Count -eq 0) {
            return [PSCustomObject]@{
                Pid = $tray.Id; Path = $exe; Mechanism = $mechanism
                Version = $binaries.ProductVersion; PeVersion = $binaries.PeVersion
                Desktop = if ($report) { $report.desktop } else { "Explorer's (inferred; this version cannot report it)" }
                TrayIcon = if ($report) { $report.tray_icon } else { 'not reported by this version' }
                QuickCapture = $status.quick.state.kind
            }
        }
        $problems += "${mechanism}: $($found -join '; ')"
        # Never leave an unverified copy holding the single-instance lock.
        Stop-StillpointInstances -Channel $channel
    }
    throw "Interactive startup could not be verified. $($problems -join ' | ')"
}

function Write-StillpointStartup {
    <# Prints the startup result and returns the script's exit code: 0 verified, 4 not. #>
    param([Parameter(Mandatory = $true)][string]$ExePath)
    try {
        $live = Start-StillpointInteractive -ExePath $ExePath
        Write-Host ("STARTUP  : verified - PID {0} on {1}, tray icon: {2}, quick capture: {3} (via {4})" -f $live.Pid, $live.Desktop, $live.TrayIcon, $live.QuickCapture, $live.Mechanism)
        return 0
    } catch {
        Write-Host "STARTUP  : NOT VERIFIED - $($_.Exception.Message)" -ForegroundColor Yellow
        Write-Host "           Try starting it from the Start menu or Explorer: $ExePath"
        return 4
    }
}

function Set-StillpointShortcut {
    param(
        [Parameter(Mandatory = $true)][string]$ShortcutPath,
        [Parameter(Mandatory = $true)][string]$TargetPath,
        [string]$Arguments = "",
        [string]$WorkingDirectory = "",
        [string]$IconLocation = "",
        [string]$Description = "",
        [int]$WindowStyle = 1
    )
    $parent = Split-Path -Parent $ShortcutPath
    if (-not (Test-Path $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    $ws = New-Object -ComObject WScript.Shell
    $sc = $ws.CreateShortcut($ShortcutPath)
    $sc.TargetPath = $TargetPath
    if (-not [string]::IsNullOrEmpty($Arguments)) { $sc.Arguments = $Arguments }
    if (-not [string]::IsNullOrEmpty($WorkingDirectory)) { $sc.WorkingDirectory = $WorkingDirectory }
    if (-not [string]::IsNullOrEmpty($IconLocation)) { $sc.IconLocation = $IconLocation }
    if (-not [string]::IsNullOrEmpty($Description)) { $sc.Description = $Description }
    $sc.WindowStyle = $WindowStyle
    $sc.Save()
}

function Get-PowerShellHostExecutable {
    $pwsh = Get-Command pwsh.exe -ErrorAction SilentlyContinue
    if ($pwsh -and (Test-Path $pwsh.Source)) {
        return $pwsh.Source
    }
    return (Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe")
}
