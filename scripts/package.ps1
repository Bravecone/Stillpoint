<#
.SYNOPSIS
    Builds the portable copy and the two distributable packages from a release build.
.DESCRIPTION
    dist\Stillpoint-portable\                       ready to run; updated in place, data\ kept
    dist\packages\Stillpoint-<version>-portable.zip unpack anywhere and run stillpoint.exe
    dist\packages\Stillpoint-<version>-setup.zip    unpack and run "Install or update.cmd"
    dist\packages\SHA256SUMS.txt                     checksums of both
    Packages are staged in a new folder from the build output only, so personal settings and
    captures cannot end up in them. release-manifest.json inside lists every file with its hash;
    the installer checks it. It also names the commit of the programs, the commit of everything
    else in the package, and the tools (build-info.json of build-release.ps1). The same input gives the same zip on the same PowerShell version.
.PARAMETER Force
    Replaces an existing package of the same version whose content differs.
.PARAMETER NoPortableCopy
    Builds only the zips.
#>
[CmdletBinding()]
param([string]$SourceDir = '', [string]$OutputDir = '', [switch]$Force, [switch]$NoPortableCopy)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')
. (Join-Path $PSScriptRoot 'build-record.ps1')
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem

function New-ZipFromFolder([string]$Folder, [string]$Zip) {
    # Sorted names and one fixed date, so that equal content gives an equal file.
    $date = New-Object DateTimeOffset(2000, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
    $archive = [IO.Compression.ZipFile]::Open($Zip, 'Create')
    try {
        $names = [string[]]@(Get-ChildItem -LiteralPath $Folder -Recurse -File | ForEach-Object { $_.FullName.Substring($Folder.Length + 1) })
        [Array]::Sort($names, [StringComparer]::Ordinal)
        foreach ($n in $names) {
            $entry = $archive.CreateEntry(($n -replace '\\', '/'), 'Optimal')
            $entry.LastWriteTime = $date
            $out = $entry.Open()
            try { $bytes = [IO.File]::ReadAllBytes((Join-Path $Folder $n)); $out.Write($bytes, 0, $bytes.Length) } finally { $out.Dispose() }
        }
    } finally { $archive.Dispose() }
}

$root = Get-StillpointProjectRoot
if (-not $SourceDir) { $SourceDir = Join-Path $root 'target\release' }
if (-not $OutputDir) { $OutputDir = Join-Path $root 'dist' }

$bin = Test-StillpointBinaries -BinDir $SourceDir
Write-Host "BINARIES : valid - $($bin.ProductVersion) (PE $($bin.PeVersion))"
Write-StillpointStaleBuildWarning -ProjectRoot $root -BinDir $SourceDir

# Only a record that belongs to exactly these programs counts.
$info = $null
$infoPath = Join-Path $SourceDir 'build-info.json'
if (Test-Path -LiteralPath $infoPath) {
    $info = Get-Content -LiteralPath $infoPath -Raw | ConvertFrom-Json
    $same = @($info.programs | Where-Object { (Get-StillpointFileHash (Join-Path $SourceDir $_.name)) -eq $_.sha256 })
    if ($same.Count -ne 2) { $info = $null }
}
if (-not $info) { Write-Host 'WARNING  : no record of this build (build-info.json). The package cannot be traced to its source.' -ForegroundColor Yellow }
$packaging = Get-StillpointCommit $root

$stage = Join-Path ([IO.Path]::GetTempPath()) ('stillpoint-package-' + [guid]::NewGuid().ToString('N'))
$portable = Join-Path $stage 'portable\Stillpoint'
$setup = Join-Path $stage 'setup\Stillpoint-setup'
$packages = Join-Path $OutputDir 'packages'
$code = 0
try {
    foreach ($dir in $portable, (Join-Path $setup 'tools'), $packages) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    foreach ($dir in $portable, $setup) {
        Copy-Item -LiteralPath $bin.AppExe, $bin.SettingsExe -Destination $dir
        $readme = if ($dir -eq $portable) { 'README-PORTABLE.txt' } else { 'README-USER.txt' }
        Copy-Item -LiteralPath (Join-Path $root "docs\$readme") -Destination (Join-Path $dir 'README.txt')
        Copy-Item -LiteralPath (Join-Path $root 'docs\config.example.toml'), (Join-Path $root 'THIRD-PARTY-NOTICES.txt'), (Join-Path $root 'LICENSE.txt') -Destination $dir
    }
    Set-Content -LiteralPath (Join-Path $portable 'portable.txt') -Encoding ASCII -Value @(
        'This file makes this copy of Stillpoint portable.'
        'Settings, captures, and temporary files stay in the "data" folder next to it.'
        'Delete this file to use %LOCALAPPDATA%\Stillpoint instead.'
    )
    foreach ($name in 'InteractiveLaunch.psm1', 'stillpoint-common.ps1', 'install.ps1', 'status.ps1', 'restart.ps1', 'rollback.ps1', 'uninstall.ps1') {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination (Join-Path $setup 'tools')
    }
    Set-Content -LiteralPath (Join-Path $setup 'Install or update.cmd') -Encoding ASCII -Value @(
        '@echo off'
        'rem Installs or updates Stillpoint for the current user. No administrator rights needed.'
        'powershell.exe -NoProfile -File "%~dp0tools\install.ps1" %*'
        'set "result=%errorlevel%"'
        'echo.'
        'pause'
        'exit /b %result%'
    )
    foreach ($dir in $portable, $setup) {
        $names = [string[]]@(Get-ChildItem -LiteralPath $dir -Recurse -File | ForEach-Object { $_.FullName.Substring($dir.Length + 1) })
        [Array]::Sort($names, [StringComparer]::Ordinal)
        Write-StillpointJson (Join-Path $dir 'release-manifest.json') ([ordered]@{
            product_version = $bin.ProductVersion; pe_version = $bin.PeVersion
            source_commit = $(if ($info) { $info.source_commit } else { '' }); source_clean = [bool]($info -and $info.source_clean)
            packaging_commit = $packaging.Id; packaging_clean = $packaging.Clean
            build_tools = $(if ($info) { [ordered]@{ compiler = $info.compiler; msvc = $info.msvc; windows_sdk = $info.windows_sdk } } else { $null })
            cargo_lock_sha256 = Get-StillpointFileHash (Join-Path $root 'Cargo.lock')
            files = @($names | ForEach-Object { New-StillpointFileRecord (Join-Path $dir $_) $_ })
        })
    }
    $null = Assert-StillpointRelease $setup

    $safe = $bin.ProductVersion -replace '[^A-Za-z0-9._+-]', '_'
    $built = @(foreach ($kind in 'portable', 'setup') {
        $name = "Stillpoint-$safe-$kind.zip"
        New-ZipFromFolder (Join-Path $stage $kind) (Join-Path $stage $name)
        [PSCustomObject]@{ Name = $name; Hash = Get-StillpointFileHash (Join-Path $stage $name) }
    })
    foreach ($z in $built) {
        $target = Join-Path $packages $z.Name
        if ((Test-Path -LiteralPath $target) -and -not $Force -and (Get-StillpointFileHash $target) -ne $z.Hash) {
            throw "A different package with the same version exists: $target. Use -Force to replace it."
        }
    }
    foreach ($z in $built) {
        $target = Join-Path $packages $z.Name
        Copy-Item -LiteralPath (Join-Path $stage $z.Name) -Destination $target -Force
        if ((Get-StillpointFileHash $target) -ne $z.Hash) { throw "The package was not written correctly: $target" }
        Write-Host ('PACKAGE  : {0} ({1:N1} MB)' -f $target, ((Get-Item -LiteralPath $target).Length / 1MB))
    }
    [IO.File]::WriteAllText((Join-Path $packages 'SHA256SUMS.txt'), (($built | ForEach-Object { "$($_.Hash)  $($_.Name)`r`n" }) -join ''))

    if (-not $NoPortableCopy) {
        # Replaces only files we ship; never touches data\ or an old config.toml.
        $live = Join-Path $OutputDir 'Stillpoint-portable'
        $files = @(Get-ChildItem -LiteralPath $portable -File | ForEach-Object {
            $r = New-StillpointFileRecord $_.FullName $_.Name
            [PSCustomObject]@{ name = $r.name; sha256 = $r.sha256; size = $r.size; source = $_.FullName }
        })
        $refused = @(Test-StillpointDestinations -Dir $live -Names @($files | ForEach-Object { $_.name }))
        if ($refused.Count -gt 0) {
            Write-Host "PORTABLE : NOT UPDATED - Windows refuses to create $($refused -join ', '). Security software may be blocking them." -ForegroundColor Yellow
            $code = $StillpointExit.Incomplete
        } else {
            Install-StillpointFiles -InstallDir $live -Files $files
            Write-StillpointLeftovers @(Remove-StillpointLeftovers -InstallDir $live)
            Write-Host "PORTABLE : $live"
        }
    }
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}
exit $code
