# Starts programs on the signed-in user's desktop from any shell, including sandboxes and services.
#
# Why: a child process inherits its parent's desktop. Sandboxes and services can sit on a
# desktop of their own and in a job that kills its children. A program started from
# there directly has the right session, user, and path, but nobody can see it. Leaving the
# job (CREATE_BREAKAWAY_FROM_JOB) does not change the desktop. So Explorer, which already
# runs on the user's desktop, is asked to start the program instead.
#
# Reusable as is: nothing here is specific to Stillpoint. Windows PowerShell 5.1 and
# PowerShell 7. No admin rights, stored credentials, or Add-Type (which writes a compiled
# DLL to %TEMP%).

Set-StrictMode -Version 2.0

function Get-UserShell {
    <#
    .SYNOPSIS
        The Explorer process of the current user's interactive session, or $null.
    #>
    $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $session = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
    $shells = foreach ($p in @(Get-CimInstance Win32_Process -Filter "Name='explorer.exe'")) {
        if ([int]$p.SessionId -le 0) { continue }
        $owner = Invoke-CimMethod -InputObject $p -MethodName GetOwnerSid -ErrorAction SilentlyContinue
        if ($owner -and $owner.Sid -eq $sid) { $p }
    }
    $shells | Sort-Object @{ Expression = { [int]$_.SessionId -ne $session } }, CreationDate |
        Select-Object -First 1 ProcessId, SessionId
}

function Start-ViaExplorer([string]$FilePath, [string]$Arguments, [string]$WorkingDirectory) {
    # Shell.Application alone would run ShellExecute inside this process, on this desktop.
    # The desktop window's own automation object runs it inside Explorer.
    $windows = $null; $desktop = $null
    try {
        $type = [Type]::GetTypeFromCLSID([Guid]'9BA05972-F6A8-11CF-A442-00A0C90A8F39')  # ShellWindows
        $windows = [Activator]::CreateInstance($type)
        $hwnd = 0
        $desktop = $windows.FindWindowSW($null, $null, 8, [ref]$hwnd, 1)  # SWC_DESKTOP, SWFO_NEEDDISPATCH
        if (-not $desktop -or $hwnd -eq 0) { throw 'Explorer has no desktop window.' }
        $null = $desktop.Document.Application.ShellExecute($FilePath, $Arguments, $WorkingDirectory, 'open', 1)
    } finally {
        foreach ($o in @($desktop, $windows)) {
            if ($o -and [Runtime.InteropServices.Marshal]::IsComObject($o)) {
                [void][Runtime.InteropServices.Marshal]::ReleaseComObject($o)
            }
        }
    }
}

function Start-ViaScheduledTask([string]$FilePath, [string]$Arguments, [string]$WorkingDirectory) {
    # Fallback: a one-shot, non-elevated task in the user's session, deleted right away.
    $name = 'InteractiveLaunch-' + [guid]::NewGuid().ToString('N')
    $service = New-Object -ComObject Schedule.Service
    $service.Connect()
    $root = $service.GetFolder('\')
    $task = $service.NewTask(0)
    $task.Principal.LogonType = 3   # interactive token
    $task.Principal.RunLevel = 0    # not elevated
    $task.Settings.AllowDemandStart = $true
    $task.Settings.Hidden = $true
    $task.Settings.DisallowStartIfOnBatteries = $false
    $task.Settings.StopIfGoingOnBatteries = $false
    $task.Settings.ExecutionTimeLimit = 'PT0S'  # the default would end the program after 3 days
    $action = $task.Actions.Create(0)
    $action.Path = $FilePath
    $action.Arguments = $Arguments
    $action.WorkingDirectory = $WorkingDirectory
    try {
        $registered = $root.RegisterTaskDefinition($name, $task, 6, $null, $null, 3)
        [void]$registered.Run($null)
        Start-Sleep -Milliseconds 500
    } finally {
        try { $root.DeleteTask($name, 0) } catch { }
    }
}

function Start-OnUserDesktop {
    <#
    .SYNOPSIS
        Starts a program on the user's desktop, outside the caller's job. Throws if it cannot
        be handed over. Returning does not prove that the program works: verify that separately,
        ideally with Get-UserDesktopReport.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string]$Arguments = '',
        [string]$WorkingDirectory = '',
        [ValidateSet('Explorer', 'ScheduledTask')][string]$Mechanism = 'Explorer'
    )
    $full = (Resolve-Path -LiteralPath $FilePath).ProviderPath
    if (-not $WorkingDirectory) { $WorkingDirectory = Split-Path -Parent $full }
    if (-not (Get-UserShell)) { throw 'No Explorer shell is running for this user; nobody is signed in to a desktop.' }
    if ($Mechanism -eq 'Explorer') {
        Start-ViaExplorer $full $Arguments $WorkingDirectory
    } else {
        Start-ViaScheduledTask $full $Arguments $WorkingDirectory
    }
}

function Get-UserDesktopReport {
    <#
    .SYNOPSIS
        Runs "<FilePath> <Switch> <temp file>" on the user's desktop and returns the JSON the
        program wrote there, or $null if none appeared in time. This is how a shell that
        cannot see the user's desktop learns what is really on it.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [Parameter(Mandatory = $true)][string]$Switch,
        [ValidateSet('Explorer', 'ScheduledTask')][string]$Mechanism = 'Explorer',
        [int]$TimeoutSeconds = 6
    )
    $out = Join-Path ([IO.Path]::GetTempPath()) ('desktop-report-' + [guid]::NewGuid().ToString('N') + '.json')
    try {
        Start-OnUserDesktop -FilePath $FilePath -Arguments "$Switch `"$out`"" -Mechanism $Mechanism
        $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
        while ((Get-Date) -lt $deadline) {
            if (Test-Path -LiteralPath $out) {
                return (Get-Content -LiteralPath $out -Raw -Encoding UTF8 | ConvertFrom-Json)
            }
            Start-Sleep -Milliseconds 100
        }
        return $null
    } finally {
        Remove-Item -LiteralPath $out -Force -ErrorAction SilentlyContinue
    }
}

Export-ModuleMember -Function Get-UserShell, Start-OnUserDesktop, Get-UserDesktopReport
