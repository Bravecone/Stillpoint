<#
.SYNOPSIS
    Writes THIRD-PARTY-NOTICES.txt: every library in the Windows programs with its licence.
.DESCRIPTION
    Run it when Cargo.lock changes. Needs cargo-about (https://github.com/EmbarkStudios/cargo-about)
    and the sources of all libraries ("cargo fetch --locked"). about.toml lists the accepted
    licences; any other one stops this script.
.PARAMETER CargoAbout
    Path of cargo-about.exe, if it is not in PATH.
#>
[CmdletBinding()]
param([string]$CargoAbout = 'cargo-about')

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$json = Join-Path ([IO.Path]::GetTempPath()) ('stillpoint-notices-' + [guid]::NewGuid().ToString('N') + '.json')
Push-Location $root
try {
    & $CargoAbout -L error generate -c about.toml --workspace --locked --offline --fail --format json -o $json
    if ($LASTEXITCODE -ne 0) { throw "cargo-about failed with exit code $LASTEXITCODE." }
    # Slint keeps its licences in a folder that cargo-about does not search.
    $meta = & cargo metadata --offline --locked --format-version 1 | ConvertFrom-Json
    $slint = @($meta.packages | Where-Object { $_.name -eq 'slint' })[0]
    $slintText = Get-Content -LiteralPath (Join-Path (Split-Path -Parent $slint.manifest_path) 'LICENSES\LicenseRef-Slint-Royalty-free-2.0.md') -Raw -Encoding UTF8
    $data = Get-Content -LiteralPath $json -Raw -Encoding UTF8 | ConvertFrom-Json
} finally {
    Pop-Location
    Remove-Item -LiteralPath $json -ErrorAction SilentlyContinue
}

$line = '=' * 78
$out = New-Object Text.StringBuilder
$add = { param([string]$Text) [void]$out.Append(($Text -replace "`r", '') + "`n") }
$bundles = @($data.licenses | Where-Object { @($_.used_by | Where-Object { $_.crate.name -notlike 'stillpoint-*' }).Count -gt 0 })
& $add 'Third-party software in Stillpoint'
& $add "`nStillpoint itself is under the MIT licence (LICENSE.txt). The programs also contain the"
& $add "libraries below. Each is listed with the licence it is used under, which stays in force.`n"
& $add 'Slint (https://slint.dev), the toolkit of the Settings window, is used under the Slint'
& $add 'Royalty-free Desktop, Mobile, and Web Applications License 2.0. Settings shows the'
& $add '"Made with Slint" box under Privacy & About.'
& $add "`nThe Rust standard library is used under the MIT licence. Copyright (c) The Rust Project"
& $add 'Developers and contributors. Libraries inside it: https://github.com/rust-lang/rust, file COPYRIGHT.'
foreach ($l in $bundles) {
    $users = @($l.used_by | Where-Object { $_.crate.name -notlike 'stillpoint-*' } | ForEach-Object { "$($_.crate.name) $($_.crate.version)" } | Sort-Object -Unique)
    & $add "`n$line`n$($l.name)`nUsed by: $($users -join ', ')`n$line`n"
    & $add $l.text.Trim()
}
$slintUsers = @($data.crates | Where-Object { $_.license -like '*Slint*' -or $_.package.license -like '*Slint*' } | ForEach-Object { "$($_.package.name) $($_.package.version)" } | Sort-Object -Unique)
& $add "`n$line`nSlint Royalty-free Desktop, Mobile, and Web Applications License 2.0`nUsed by: $($slintUsers -join ', ')`n$line`n"
& $add $slintText.Trim()
$named = @($bundles | ForEach-Object { $_.used_by } | ForEach-Object { $_.crate.name }) + @($slintUsers | ForEach-Object { ($_ -split ' ')[0] })
$missing = @($data.crates | ForEach-Object { $_.package.name } | Where-Object { $_ -notlike 'stillpoint-*' -and $named -notcontains $_ } | Sort-Object -Unique)
if ($missing.Count -gt 0) { throw "No licence text for: $($missing -join ', ')" }
$target = Join-Path $root 'THIRD-PARTY-NOTICES.txt'
[IO.File]::WriteAllText($target, $out.ToString(), (New-Object Text.UTF8Encoding $false))
Write-Host "WRITTEN  : $target, $($bundles.Count) licence texts, $([Math]::Round((Get-Item -LiteralPath $target).Length / 1KB)) KB"
