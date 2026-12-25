<#
.SYNOPSIS
    Builds the release executables reproducibly and without personal paths in them.
.DESCRIPTION
    Rust writes source file paths into programs for panic messages, and those paths contain the
    Windows user name. This replaces them with neutral ones, then checks the result.
    The unstable cargo setting for this (trim-paths) is not needed.
    /Brepro makes the linker derive timestamps and IDs from the content, so that the same source
    and tools give the same bytes in any folder. See docs/BUILDING.md.
    The C runtime is built in, because not every computer has VCRUNTIME140.dll.
    build-info.json beside the programs records the commit, the tools, and the hashes.
    package.ps1 puts it into the package.
#>
[CmdletBinding()]
param([string]$TargetDir = '')

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'stillpoint-common.ps1')
. (Join-Path $PSScriptRoot 'build-record.ps1')
$root = Get-StillpointProjectRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'target' }
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }

$before = $env:CARGO_ENCODED_RUSTFLAGS
# Later mappings win, so the most specific folder comes last.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$($env:USERPROFILE)=home"
    "--remap-path-prefix=$cargoHome=cargo"
    "--remap-path-prefix=$root=stillpoint"
    '-Clink-arg=/Brepro'
    '-Ctarget-feature=+crt-static'
) -join [char]0x1f
Push-Location $root
try {
    & cargo build --workspace --release --offline --locked --target-dir $TargetDir
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE." }
} finally {
    Pop-Location
    $env:CARGO_ENCODED_RUSTFLAGS = $before
}

$latin1 = [Text.Encoding]::GetEncoding(28591)
$programs = @()
$linker = ''
foreach ($name in 'stillpoint.exe', 'stillpoint-settings.exe') {
    $exe = Join-Path $TargetDir "release\$name"
    $bytes = [IO.File]::ReadAllBytes($exe)
    $user = [regex]::Escape((Split-Path -Leaf $env:USERPROFILE))
    # Both ways Windows programs store text: one byte per character, and two.
    foreach ($text in $latin1.GetString($bytes), ($latin1.GetString($bytes) -replace "`0", '')) {
        $hit = [regex]::Match($text, "(?i)users[\\/]+$user[\\/]")
        if ($hit.Success) { throw "$name still contains a path with the Windows user name." }
    }
    $hit = [regex]::Match($latin1.GetString($bytes), '(?i)(vcruntime|msvcp)\d+\w*\.dll')
    if ($hit.Success) { throw "$name needs $($hit.Value), which not every computer has." }
    # The public pages promise this. Looks for the names anywhere, also for loading at run time.
    $hit = [regex]::Match(($latin1.GetString($bytes) -replace "`0", ''), '(?i)(ws2_32|mswsock|winhttp|wininet|urlmon|dnsapi|iphlpapi|webio|httpapi)(\.dll)?')
    if ($hit.Success) { throw "$name mentions the networking library $($hit.Value)." }
    $version = "$(& $exe --version | Out-String)".Trim()
    # The linker writes its own version into the program.
    $pe = [BitConverter]::ToInt32($bytes, 0x3C)
    $linker = "$($bytes[$pe + 26]).$($bytes[$pe + 27])"
    $programs += New-StillpointFileRecord $exe $name
    Write-Host "BUILT    : $exe"
    Write-Host "           $version"
    Write-Host "           SHA-256 $(Get-StillpointFileHash $exe), linker $linker"
}
$tools = Get-StillpointBuildTools $linker
$commit = Get-StillpointCommit $root
Write-StillpointJson (Join-Path $TargetDir 'release\build-info.json') ([ordered]@{
    source_commit = $commit.Id; source_clean = $commit.Clean; compiler = "$(Push-Location $root; try { & rustc --version } finally { Pop-Location })".Trim()
    msvc = $tools.Msvc; windows_sdk = $tools.Sdk; programs = $programs
})
Write-Host "TOOLS    : $(& rustc --version), MSVC $($tools.Msvc), Windows SDK $($tools.Sdk)"
if ($version -match 'dirty') { Write-Host 'WARNING  : the source has uncommitted changes. Commit them before building a release.' -ForegroundColor Yellow }
