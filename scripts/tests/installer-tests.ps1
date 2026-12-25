<#
.SYNOPSIS
    Tests install, update, rollback, status, and uninstall with real builds, away from the real
    installation: everything is under -Root and HKCU:\Software\StillpointIsolated.
.DESCRIPTION
    Never starts the tray host. Part "editor" opens one Image Editor on the desktop for a few
    seconds, to check an update while it is open; "all" leaves that part out. The parts can run
    at the same time with different -Root folders.
.PARAMETER Builds
    Three folders with different versions, oldest first. The last must be the current source.
.PARAMETER Former
    An unpacked Aetherlight setup package (0.3.2), for part "former": the change to Stillpoint.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string[]]$Builds,
    [Parameter(Mandatory = $true)][string]$Root,
    [ValidateSet('all', 'install', 'recovery', 'rollback', 'former', 'editor')][string]$Part = 'all',
    [string]$Former = ''
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
if ($Builds.Count -eq 1) { $Builds = $Builds[0] -split ';' }
$scripts = Split-Path -Parent $PSScriptRoot
. (Join-Path $scripts 'stillpoint-common.ps1')
if ($Part -eq 'former' -and -not $Former) { throw 'Part "former" needs -Former.' }
$psExe = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
if (Test-Path -LiteralPath $Root) { throw "Choose a new folder: $Root exists." }
New-Item -ItemType Directory -Path $Root | Out-Null
$Root = (Resolve-Path -LiteralPath $Root).ProviderPath
$script:passed = 0; $script:failed = @()

function Check([string]$What, [bool]$Ok, $Detail = '') {
    if ($Ok) { $script:passed++; Write-Host "  ok    $What" }
    else { $script:failed += $What; Write-Host "  FAIL  $What`n$($Detail | Out-String)" -ForegroundColor Red }
}
function Run([string]$Script, [string[]]$More = @()) {
    $ErrorActionPreference = 'Continue'
    $out = & $psExe -NoProfile -NonInteractive -File $Script @More 2>&1 | Out-String
    return [PSCustomObject]@{ Code = $LASTEXITCODE; Text = $out }
}
function New-Case([string]$Name) {
    $script:case = Join-Path $Root $Name
    $script:p = Get-StillpointCanonicalPaths -IsolatedRoot $script:case
    Write-Host "`n$Name"
}
function Install($Tree, [string[]]$More = @()) { Run (Join-Path $Tree 'tools\install.ps1') (@('-IsolatedRoot', $script:case) + $More) }
function Setup($Tree) { $r = Install $Tree; if ($r.Code -ne 0) { throw "The test could not be set up: $($r.Text)" } }
function Rollback([string[]]$More = @()) { Run (Join-Path $scripts 'rollback.ps1') (@('-IsolatedRoot', $script:case) + $More) }
function Status { Run (Join-Path $scripts 'status.ps1') @('-IsolatedRoot', $script:case) }
function Snapshot([string]$Dir) {
    # Every file with its content; equal text means nothing changed.
    if (-not (Test-Path -LiteralPath $Dir)) { return 'absent' }
    return (Get-ChildItem -LiteralPath $Dir -Recurse -File | Sort-Object FullName | ForEach-Object { "$($_.FullName) $(Get-StillpointFileHash $_.FullName)" }) -join "`n"
}
function Flip([string]$Path) { $b = [IO.File]::ReadAllBytes($Path); $b[-1] = $b[-1] -bxor 255; [IO.File]::WriteAllBytes($Path, $b) }
function Version { (Get-StillpointInstallState $script:p).Version }
function Copy-Tree($From, [string]$Name) { $to = Join-Path $Root $Name; Copy-Item -LiteralPath $From -Destination $to -Recurse; return $to }

try {
    Write-Host 'packages'
    $trees = @(); $versions = @()
    foreach ($i in 0..2) {
        $out = Join-Path $Root "out$i"
        $r = Run (Join-Path $scripts 'package.ps1') @('-SourceDir', $Builds[$i], '-OutputDir', $out, '-NoPortableCopy')
        $zip = @(Get-ChildItem -LiteralPath (Join-Path $out 'packages') -Filter '*-setup.zip')
        Check "package $i is built" ($r.Code -eq 0 -and $zip.Count -eq 1) $r.Text
        # Not Expand-Archive: Windows PowerShell started from PowerShell 7 can load the wrong one.
        [IO.Compression.ZipFile]::ExtractToDirectory($zip[0].FullName, (Join-Path $Root "tree$i"))
        $trees += Join-Path $Root "tree$i\Stillpoint-setup"
        $versions += (Read-StillpointJson (Join-Path $trees[$i] 'release-manifest.json')).product_version
    }
    if ($Part -in 'all', 'install') {
    $hash = Get-StillpointFileHash $zip[0].FullName
    $r = Run (Join-Path $scripts 'package.ps1') @('-SourceDir', $Builds[2], '-OutputDir', $out, '-NoPortableCopy')
    Check 'packaging again gives the same file' ($r.Code -eq 0 -and (Get-StillpointFileHash $zip[0].FullName) -eq $hash) $r.Text
    Flip $zip[0].FullName
    $r = Run (Join-Path $scripts 'package.ps1') @('-SourceDir', $Builds[2], '-OutputDir', $out, '-NoPortableCopy')
    Check 'a different package of the same version is not overwritten' ($r.Code -ne 0) $r.Text

    New-Case 'starting from the package'
    $cmd = Join-Path $trees[2] 'Install or update.cmd'
    # No input, so that "pause" returns at once.
    $text = $null | & $env:ComSpec /d /c "`"$cmd`" -CheckOnly -IsolatedRoot `"$case`"" 2>&1 | Out-String
    Check 'Install or update.cmd runs under the normal execution policy' ($LASTEXITCODE -eq 0 -and $text -match 'ready to install') $text

    New-Case 'fresh install and later damage'
    $r = Install $trees[2] @('-CheckOnly')
    Check 'checking only installs nothing' ($r.Code -eq 0 -and -not (Test-Path -LiteralPath $p.InstallDir) -and -not (Test-Path -LiteralPath $p.StartMenuDir) -and @(Get-ChildItem -LiteralPath $case -Recurse -File -ErrorAction SilentlyContinue).Count -eq 0) $r.Text
    $r = Install $trees[2]
    Check 'installs' ($r.Code -eq 0 -and (Version) -eq $versions[2]) $r.Text
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $p.StartMenuDir 'Restart Stillpoint.lnk')).Arguments
    $starts = @(Get-Content -LiteralPath $cmd -Raw; $link; Get-StillpointRegistryValue $p.UninstallRegPath 'UninstallString')
    Check 'nothing overrides the execution policy' (@($starts | Where-Object { $_ -notmatch '-File' -or $_ -match '-ex|bypass' }).Count -eq 0) $starts
    Check 'no unfinished update recorded' (-not (Test-Path -LiteralPath $p.JournalPath))
    Check 'Windows Startup stays off' ($null -eq (Get-StillpointRegistryValue $p.RunRegPath $p.RunRegName))
    $r = Status; Check 'status: in order' ($r.Code -eq 0) $r.Text
    Remove-Item -LiteralPath (Join-Path $p.InstallDir 'stillpoint-settings.exe')
    $r = Status; Check 'status: finds a file that disappeared later' ($r.Code -eq 3 -and $r.Text -match 'missing: stillpoint-settings.exe') $r.Text
    $r = Install $trees[2]; Check 'installing again repairs it' ($r.Code -eq 0 -and (Status).Code -eq 0) $r.Text
    Flip (Join-Path $p.InstallDir 'stillpoint.exe')
    $r = Status; Check 'status: finds a changed file' ($r.Code -eq 3 -and $r.Text -match 'changed: stillpoint.exe') $r.Text

    New-Case 'damaged packages change nothing'
    Setup $trees[1]
    $was = Snapshot $case
    $bad = Copy-Tree $trees[2] 'bad-changed'; Flip (Join-Path $bad 'stillpoint-settings.exe')
    $r = Install $bad; Check 'changed file' ($r.Code -eq 1 -and $r.Text -match 'changed: stillpoint-settings.exe') $r.Text
    $bad = Copy-Tree $trees[2] 'bad-missing'; Remove-Item -LiteralPath (Join-Path $bad 'tools\rollback.ps1')
    $r = Install $bad; Check 'missing file' ($r.Code -eq 1 -and $r.Text -match 'missing: tools\\rollback.ps1') $r.Text
    $bad = Copy-Tree $trees[2] 'bad-added'; Set-Content -LiteralPath (Join-Path $bad 'version.dll') -Value 'x'
    $r = Install $bad; Check 'added file that could run' ($r.Code -eq 1 -and $r.Text -match 'not part of the package: version.dll') $r.Text
    $bad = Copy-Tree $trees[2] 'bad-nomanifest'; Remove-Item -LiteralPath (Join-Path $bad 'release-manifest.json')
    $r = Install $bad; Check 'no manifest' ($r.Code -eq 1) $r.Text
    Check 'installation is untouched' ((Snapshot $case) -eq $was)

    }
    if ($Part -in 'all', 'recovery') {
    New-Case 'blocked and failing updates'
    Setup $trees[1]
    $tools = $p.ToolsDir
    Remove-Item -LiteralPath (Join-Path $tools 'status.ps1')
    $was = Snapshot $case
    $me = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl = Get-Acl -LiteralPath $tools
    $deny = New-Object Security.AccessControl.FileSystemAccessRule($me, 'CreateFiles', 'Deny')
    $acl.AddAccessRule($deny); Set-Acl -LiteralPath $tools -AclObject $acl
    $r = Install $trees[2]
    $acl = Get-Acl -LiteralPath $tools; $null = $acl.RemoveAccessRule($deny); Set-Acl -LiteralPath $tools -AclObject $acl
    Check 'a refused path is reported before anything changes' ($r.Code -eq 1 -and $r.Text -match 'BLOCKED.*status.ps1' -and (Snapshot $case) -eq $was) $r.Text
    Remove-Item -LiteralPath $p.StartMenuDir -Recurse
    Set-Content -LiteralPath $p.StartMenuDir -Value 'a file where the folder should be'
    $was = Snapshot $case
    $r = Install $trees[2]
    Check 'so is a refused shortcut' ($r.Code -eq 1 -and $r.Text -match 'BLOCKED.*Settings.lnk' -and (Snapshot $case) -eq $was) $r.Text
    Remove-Item -LiteralPath $p.StartMenuDir
    Setup $trees[1]
    $was = Snapshot $p.InstallDir
    $held = [IO.File]::Open((Join-Path $tools 'uninstall.ps1'), 'Open', 'Read', 'Read')
    try { $r = Install $trees[2] } finally { $held.Dispose() }
    Check 'a failure halfway puts every file back' ($r.Code -eq 1 -and $r.Text -match 'put back and verified' -and (Snapshot $p.InstallDir) -eq $was) $r.Text
    Check 'and leaves no unfinished update' (-not (Test-Path -LiteralPath $p.JournalPath) -and (Status).Code -eq 0)
    $mutex = Enter-StillpointDeployment $p
    try { $r = Install $trees[2] } finally { Exit-StillpointDeployment $mutex }
    Check 'two deployments cannot overlap' ($r.Code -eq 1 -and $r.Text -match 'is running') $r.Text

    New-Case 'interrupted update'
    Setup $trees[1]
    Setup $trees[1]; $saved = @(Get-StillpointBackups $p)[0].Name
    Copy-Item -LiteralPath (Join-Path $trees[2] 'stillpoint.exe') -Destination $p.InstallDir -Force
    Set-Content -LiteralPath (Join-Path $p.InstallDir 'stillpoint-settings.exe.0123abcd.new') -Value 'half'
    Set-StillpointJournal $p 'update' 'replacing-files' $versions[1] $versions[2] $saved
    $r = Status; Check 'status reports it' ($r.Code -eq 3 -and $r.Text -match 'did not finish') $r.Text
    $held = [IO.File]::Open((Join-Path $p.ToolsDir 'uninstall.ps1'), 'Open', 'Read', 'Read')
    try { $r = Install $trees[2] } finally { $held.Dispose() }
    Check 'another failure is reported as incomplete' ($r.Code -eq 3 -and (Test-Path -LiteralPath $p.JournalPath)) $r.Text
    $r = Install $trees[2]
    Check 'the next install finishes it' ($r.Code -eq 0 -and (Status).Code -eq 0) $r.Text
    Check 'the mixed files were not saved as a backup' (@(Get-StillpointBackups $p).Count -eq 1)
    Check 'leftovers are gone' (@(Get-StillpointLeftovers $p.InstallDir).Count -eq 0)
    $r = Rollback; Check 'rollback returns to the version before it' ($r.Code -eq 0 -and (Version) -eq $versions[1]) $r.Text

    }
    if ($Part -in 'all', 'rollback') {
    New-Case 'update from an older installer'
    New-Item -ItemType Directory -Path (Join-Path $p.LegacyBackupsDir 'old_backup') -Force | Out-Null
    foreach ($n in 'stillpoint.exe', 'stillpoint-settings.exe') {
        Copy-Item -LiteralPath (Join-Path $Builds[1] $n) -Destination $p.InstallDir
        Copy-Item -LiteralPath (Join-Path $Builds[0] $n) -Destination (Join-Path $p.LegacyBackupsDir 'old_backup')
    }
    Write-StillpointJson $p.ManifestPath @{ product_version = $versions[1] }
    New-Item -Path $p.RunRegPath -Force | Out-Null
    Set-ItemProperty -LiteralPath $p.RunRegPath -Name $p.RunRegName -Value 'C:\old\stillpoint.exe'
    New-Item -ItemType Directory -Path $p.CapturesDir -Force | Out-Null
    Set-Content -LiteralPath $p.ConfigPath -Value 'keep = true'
    Set-Content -LiteralPath (Join-Path $p.InstallDir 'config.toml') -Value 'mine = true'
    $r = Install $trees[2]
    Check 'updates' ($r.Code -eq 0 -and (Version) -eq $versions[2]) $r.Text
    Check 'keeps Windows Startup and corrects its path' ((Get-StillpointRegistryValue $p.RunRegPath $p.RunRegName) -eq "`"$($p.InstallDir)\stillpoint.exe`"")
    $all = @(Get-StillpointBackups $p)
    Check 'the new backup is outside the install folder' (@($all | Where-Object { $_.Version -eq $versions[1] -and -not $_.Path.StartsWith("$($p.InstallDir)\") }).Count -eq 1)
    Check 'the old-style backup is still offered' (@($all | Where-Object { $_.Name -eq 'old_backup' }).Count -eq 1)
    Remove-Item -LiteralPath $p.InstallDir -Recurse -Force
    Check 'the new backup survives losing the install folder' (@(Get-StillpointBackups $p | Where-Object { @(Test-StillpointBackup $_).Count -eq 0 }).Count -eq 1)
    $r = Install $trees[2]
    Set-Content -LiteralPath (Join-Path $p.InstallDir 'config.toml') -Value 'mine = true'
    $r = Run (Join-Path $scripts 'uninstall.ps1') @('-IsolatedRoot', $case)
    Check 'uninstalls' ($r.Code -eq 0 -and -not (Test-Path -LiteralPath $p.UninstallRegPath) -and -not (Test-Path -LiteralPath $p.StartMenuDir) -and -not (Test-Path -LiteralPath $p.BackupsDir)) $r.Text
    Check 'keeps settings, also one in the install folder' ((Test-Path -LiteralPath $p.ConfigPath) -and (Get-ChildItem -LiteralPath $p.InstallDir).Name -eq 'config.toml') (Snapshot $case)

    New-Case 'rollback'
    foreach ($t in $trees) { $r = Install $t; if ($r.Code -ne 0) { Check 'installs in order' $false $r.Text } }
    $r = Rollback; Check 'first goes back one version' ($r.Code -eq 0 -and (Version) -eq $versions[1]) $r.Text
    $r = Rollback; Check 'then another' ($r.Code -eq 0 -and (Version) -eq $versions[0]) $r.Text
    $r = Rollback; Check 'then says there is no older one' ($r.Code -eq 1 -and $r.Text -match 'no older version' -and (Version) -eq $versions[0]) $r.Text
    $newest = @(Get-StillpointBackups $p | Where-Object { $_.Version -eq $versions[2] })[0]
    $r = Rollback @('-BackupName', $newest.Name); Check 'the undone version can be chosen' ($r.Code -eq 0 -and (Version) -eq $versions[2]) $r.Text
    $r = Status; Check 'status: in order' ($r.Code -eq 0) $r.Text
    $middle = @(Get-StillpointBackups $p | Where-Object { $_.Version -eq $versions[1] })[0]
    Flip (Join-Path $middle.Path 'stillpoint.exe')
    $r = Rollback @('-BackupName', $middle.Name); Check 'a damaged backup is refused' ($r.Code -eq 1 -and (Version) -eq $versions[2]) $r.Text
    $r = Rollback; Check 'and skipped by default' ($r.Code -eq 0 -and (Version) -eq $versions[0]) $r.Text

    New-Case 'pruning'
    foreach ($i in 1..7) { Write-StillpointJson (Join-Path $p.BackupsDir "2026010$i-000000_x\backup-manifest.json") @{ product_version = 'x'; made_by = 'update'; source_state = 'verified'; files = @(@{ name = 'a'; sha256 = 'b' }) } }
    Remove-StillpointOldBackups -Paths $p -InUse @('20260101-000000_x')
    $left = (Get-ChildItem -LiteralPath $p.BackupsDir).Name -join ' '
    Check 'keeps the newest five and the one in use' ($left -eq '20260101-000000_x 20260103-000000_x 20260104-000000_x 20260105-000000_x 20260106-000000_x 20260107-000000_x') $left

    Write-Host "`nstopping"
    # In a scope of its own, with stand-ins: nothing is started or stopped here.
    $asked = & {
        $script:started = @(); $script:list = 0
        function Start-OnUserDesktop { param($FilePath, $Arguments) $script:started += $Arguments }
        function Get-StillpointRunningProcesses { param($Under, [switch]$Former, $Channel) if ($script:list++ % 2 -eq 0) { [PSCustomObject]@{ Id = 2147483646; Role = 'Tray'; Path = 'X:\stillpoint.exe' } } }
        Stop-StillpointInstances -Under $p.IsolatedRoot -Reason rollback *> $null
        $test = $script:started.Count
        $script:started = @(); $script:list = 0
        Stop-StillpointInstances -Reason rollback *> $null
        "$test $($script:started -join ',')"
    }
    Check 'a test never asks on the desktop of the user, normal use does' ($asked -eq '0 --quit --reason rollback') $asked

    Write-Host "`nunsaved work"
    $editor = [PSCustomObject]@{ Id = 7; Role = 'Editor' }
    $report = { param($unsaved, $capturing) [PSCustomObject]@{ editors = @([PSCustomObject]@{ pid = 7; unsaved = $unsaved }); capturing = $capturing } }
    Check 'saved editor is safe' (Get-StillpointOpenWork @($editor) (& $report $false $false)).Safe
    Check 'unsaved editor is not' (-not (Get-StillpointOpenWork @($editor) (& $report $true $false)).Safe)
    Check 'capture in progress is not' (-not (Get-StillpointOpenWork @() (& $report $false $true)).Safe)
    Check 'no report is not' (-not (Get-StillpointOpenWork @($editor) $null).Safe)
    Check 'editor missing from the report is not' (-not (Get-StillpointOpenWork @([PSCustomObject]@{ Id = 8; Role = 'Editor' }) (& $report $false $false)).Safe)
    Check 'report of an old version is not' (-not (Get-StillpointOpenWork @($editor) ([PSCustomObject]@{ healthy = $true })).Safe)

    }
    if ($Former -and $Part -in 'all', 'former') {
    function New-FormerCase([string]$Name) {
        New-Case $Name
        $script:f = Get-FormerPaths $script:p
        $r = Run (Join-Path $Former 'tools\install.ps1') @('-IsolatedRoot', $script:case, '-EnableStartup')
        if ($r.Code -ne 0) { throw "Aetherlight could not be set up: $($r.Text)" }
        New-Item -ItemType Directory -Path (Join-Path $script:f.DataDir 'captures\2026') -Force | Out-Null
        [IO.File]::WriteAllText((Join-Path $script:f.DataDir 'config.toml'), "save_directory = 'shots'`r`nfilename_prefix = `"Aetherlight`"`r`n")
        New-Item -ItemType Directory -Path (Join-Path $script:f.DataDir 'shots') | Out-Null
        Set-Content -LiteralPath (Join-Path $script:f.DataDir 'captures\2026\a [1].png') -Value 'one'
        Set-Content -LiteralPath (Join-Path $script:f.DataDir 'shots\b.png') -Value 'two'
        (Get-Item -LiteralPath (Join-Path $script:f.DataDir 'shots\b.png')).LastWriteTimeUtc = [DateTime]'2026-01-02T03:04:05Z'
    }
    function FormerState { (Snapshot $script:f.InstallDir) + (Snapshot $script:f.DataDir) + (Snapshot (Join-Path (Split-Path -Parent $script:f.InstallDir) 'AetherlightBackups')) }
    function Links { (Get-ChildItem -LiteralPath $script:f.StartMenuDir -ErrorAction SilentlyContinue).Name -join ' ' }
    function Startup { Get-StillpointRegistryValue $script:f.RunRegPath $script:f.RunRegName }

    New-FormerCase 'from Aetherlight and back'
    $was = FormerState; $links = Links; $startup = Startup
    Check 'Aetherlight has shortcuts and starts with Windows' ($links -and $startup) $links
    $r = Install $trees[2] @('-CheckOnly')
    Check 'checking only reports it and changes nothing' ($r.Code -eq 0 -and $r.Text -match 'FORMER.*0\.3' -and (FormerState) -eq $was -and (Links) -eq $links -and (Startup) -eq $startup -and -not (Test-Path -LiteralPath $p.UserDataDir)) $r.Text
    $r = Install $trees[2]
    Check 'installs' ($r.Code -eq 0 -and $r.Text -match 'settings and 2 captured files') $r.Text
    $same = @('config.toml', 'captures\2026\a [1].png', 'shots\b.png' | Where-Object { (Get-StillpointFileHash (Join-Path $p.UserDataDir $_)) -eq (Get-StillpointFileHash (Join-Path $f.DataDir $_)) })
    Check 'copies settings, captures, and a relative save folder' ($same.Count -eq 3) $same
    Check 'keeps the dates of captures' ((Get-Item -LiteralPath (Join-Path $p.UserDataDir 'shots\b.png')).LastWriteTimeUtc -eq (Get-Item -LiteralPath (Join-Path $f.DataDir 'shots\b.png')).LastWriteTimeUtc)
    Check 'leaves every Aetherlight file as it was' ((FormerState) -eq $was)
    Check 'takes over Windows Startup' ((Get-StillpointRegistryValue $p.RunRegPath $p.RunRegName) -eq "`"$($p.InstallDir)\stillpoint.exe`"" -and $null -eq (Startup))
    Check 'sets the old shortcuts aside' (-not (Test-Path -LiteralPath $f.StartMenuDir) -and (Test-Path -LiteralPath $f.ShortcutsDir))
    $r = Status; Check 'status: in order, going back is possible' ($r.Code -eq 0 -and $r.Text -match 'going back is possible') $r.Text
    Set-Content -LiteralPath $p.ConfigPath -Value 'newer = true'
    $r = Install $trees[2]
    Check 'a second install keeps newer settings' ($r.Code -eq 0 -and (Get-Content -LiteralPath $p.ConfigPath) -eq 'newer = true' -and $r.Text -match 'already has settings') $r.Text
    Flip $f.App
    $r = Run (Join-Path $scripts 'uninstall.ps1') @('-IsolatedRoot', $case, '-ReturnToAetherlight')
    Check 'going back to a damaged Aetherlight is refused' ($r.Code -eq 1 -and $r.Text -match 'changed: aetherlight.exe' -and (Status).Code -eq 0) $r.Text
    Flip $f.App
    $r = Run (Join-Path $p.ToolsDir 'uninstall.ps1') @('-IsolatedRoot', $case, '-ReturnToAetherlight')
    Check 'goes back' ($r.Code -eq 0 -and -not (Test-Path -LiteralPath $p.InstallDir) -and (FormerState) -eq $was) $r.Text
    Check 'with the old shortcuts and startup' ((Links) -eq $links -and (Startup) -eq $startup) (Links)
    Check 'and keeps the Stillpoint settings' ((Get-Content -LiteralPath $p.ConfigPath) -eq 'newer = true')
    $r = Run (Join-Path $f.InstallDir 'tools\status.ps1') @('-IsolatedRoot', $case)
    Check 'Aetherlight finds itself in order' ($r.Code -eq 0) $r.Text

    New-FormerCase 'from Aetherlight, then a plain uninstall'
    $was = FormerState; $links = Links
    $r = Install $trees[2] @('-DisableStartup')
    Check 'startup can be declined' ($r.Code -eq 0 -and $null -eq (Startup) -and $null -eq (Get-StillpointRegistryValue $p.RunRegPath $p.RunRegName)) $r.Text
    $r = Run (Join-Path $scripts 'uninstall.ps1') @('-IsolatedRoot', $case)
    Check 'leaves Aetherlight usable, but not starting by itself' ($r.Code -eq 0 -and (Links) -eq $links -and $null -eq (Startup) -and (FormerState) -eq $was -and -not (Test-Path -LiteralPath $p.BackupsDir)) $r.Text

    New-FormerCase 'interrupted change from Aetherlight'
    $was = FormerState; $links = Links; $startup = Startup
    New-Item -ItemType Directory -Path (Join-Path $p.UserDataDir 'shots') -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $p.UserDataDir 'shots\b.png') -Value 'other content'
    $r = Install $trees[2]
    Check 'stops at a capture with other content' ($r.Code -eq 3 -and $r.Text -match 'already exists with other content' -and (Get-Content -LiteralPath (Join-Path $p.UserDataDir 'shots\b.png')) -eq 'other content') $r.Text
    Check 'before touching the old registration' ((Links) -eq $links -and (Startup) -eq $startup -and -not (Test-Path -LiteralPath $p.ConfigPath))
    Remove-Item -LiteralPath (Join-Path $p.UserDataDir 'shots\b.png')
    $r = Install $trees[2]
    Check 'the next install finishes it' ($r.Code -eq 0 -and (Test-Path -LiteralPath $p.ConfigPath) -and (Status).Code -eq 0 -and (FormerState) -eq $was) $r.Text

    New-Case 'another product with the same name'
    New-Item -ItemType Directory -Path $p.InstallDir -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\where.exe') -Destination (Join-Path $p.InstallDir 'stillpoint.exe')
    $was = Snapshot $case
    $r = Install $trees[2]
    Check 'is not overwritten' ($r.Code -eq 1 -and $r.Text -match 'another product' -and (Snapshot $case) -eq $was) $r.Text
    Check 'is not taken for one of our processes' (-not (Test-StillpointProgram (Join-Path $p.InstallDir 'stillpoint.exe')) -and (Test-StillpointProgram (Join-Path $trees[2] 'stillpoint-settings.exe')))

    }
    if ($Part -eq 'editor') {
        New-Case 'open editor'
        Setup $trees[1]
        $app = Join-Path $p.InstallDir 'stillpoint.exe'
        # Keeps this editor's settings in the test folder.
        Set-Content -LiteralPath (Join-Path $p.InstallDir 'portable.txt') -Value 'test'
        Start-OnUserDesktop -FilePath $app -Arguments '--editor'
        $deadline = (Get-Date).AddSeconds(10); $open = $null
        while (-not $open -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 300; $open = Get-StillpointRunningProcesses -Under $case | Where-Object { $_.Role -eq 'Editor' } }
        try {
            Check 'an editor is open' ($null -ne $open)
            Start-Sleep -Seconds 1
            $r = Install $trees[2]
            Check 'updates around it' ($r.Code -eq 0 -and $r.Text -match 'no unsaved edits' -and $r.Text -match 'LEFTOVER.*in use') $r.Text
            $still = Get-StillpointRunningProcesses -Under $case | Where-Object { $_.Id -eq $open.Id }
            Check 'the editor keeps running' ($null -ne $still) $still
            Write-Host "        Windows now reports its path as $($still.Path)"
            $r = Run (Join-Path $scripts 'uninstall.ps1') @('-IsolatedRoot', $case)
            Check 'uninstall refuses while it is open' ($r.Code -eq 5 -and (Status).Code -eq 0) $r.Text
        } finally { if ($open) { Stop-Process -Id $open.Id -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500 } }
        $r = Install $trees[2]
        Check 'the next update removes the leftover' ($r.Code -eq 0 -and @(Get-StillpointLeftovers $p.InstallDir).Count -eq 0) $r.Text

        if ($Former) {
        New-Case 'open Aetherlight editor'
        $f = Get-FormerPaths $p
        $r = Run (Join-Path $Former 'tools\install.ps1') @('-IsolatedRoot', $case)
        Set-Content -LiteralPath (Join-Path $f.InstallDir 'portable.txt') -Value 'test'
        Start-OnUserDesktop -FilePath $f.App -Arguments '--editor'
        $deadline = (Get-Date).AddSeconds(10); $open = $null
        while (-not $open -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 300; $open = Get-StillpointRunningProcesses -Under $case -Former | Where-Object { $_.Role -eq 'Editor' } }
        try {
            Check 'an Aetherlight editor is open' ($null -ne $open)
            Start-Sleep -Seconds 1
            $none = @(Get-StillpointRunningProcesses -Under $case).Count
            Check 'only an Aetherlight build can say whether its edits are saved' ($none -eq 0 -and -not (Confirm-StillpointNoUnsavedWork -Paths $p -ProbeExe (Join-Path $trees[2] 'stillpoint.exe') -Former))
            $r = Install $trees[2]
            Check 'Stillpoint installs beside it' ($r.Code -eq 0 -and $r.Text -match 'no unsaved edits') $r.Text
            Check 'the Aetherlight editor keeps running' (@(Get-StillpointRunningProcesses -Under $case -Former | Where-Object { $_.Id -eq $open.Id }).Count -eq 1)
        } finally { if ($open) { Stop-Process -Id $open.Id -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500 } }
        }
    }
} finally {
    foreach ($parent in 'HKCU:\Software\StillpointIsolated', 'HKCU:\Software\AetherlightIsolated') {
    foreach ($d in Get-ChildItem -LiteralPath $Root -Directory) {
        $key = "$parent\" + (Get-StillpointCanonicalPaths -IsolatedRoot $d.FullName).IsolatedId
        if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force }
    }
    if ((Test-Path -LiteralPath $parent) -and @(Get-ChildItem -LiteralPath $parent).Count -eq 0) { Remove-Item -LiteralPath $parent -Force }
    }
}
Write-Host "`nPowerShell $($PSVersionTable.PSVersion): $($script:passed) passed, $($script:failed.Count) failed"
foreach ($f in $script:failed) { Write-Host "  FAIL  $f" -ForegroundColor Red }
exit ([int]($script:failed.Count -gt 0))
