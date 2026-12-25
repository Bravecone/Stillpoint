# What a build and a package are made from. Only for building; not part of a package.

function Get-StillpointCommit([string]$Root) {
    <# The commit of the source and whether the files are exactly those of it. Empty outside Git. #>
    $id = "$(git -C $Root rev-parse HEAD 2>$null)".Trim()
    $changes = if ($id) { git -C $Root status --porcelain 2>$null } else { 'no commit' }
    return [PSCustomObject]@{ Id = $id; Clean = -not $changes }
}

function Get-StillpointBuildTools([string]$LinkerInProgram) {
    <# The full versions of the C++ tools and the Windows SDK. The program itself contains only the
       short version of its linker; if that does not fit, the tools are not claimed to be known. #>
    $msvc = 'unknown'
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $vs = "$(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1)".Trim()
        $file = Join-Path $vs 'VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt'
        if ($vs -and (Test-Path -LiteralPath $file)) {
            $found = "$(Get-Content -LiteralPath $file -TotalCount 1)".Trim()
            if ($found.StartsWith("$LinkerInProgram.")) { $msvc = $found }
        }
    }
    $lib = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib'
    $sdk = Get-ChildItem -LiteralPath $lib -Directory -ErrorAction SilentlyContinue |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'um\x64\kernel32.lib') } | Sort-Object { [version]$_.Name } | Select-Object -Last 1
    return [PSCustomObject]@{ Msvc = $msvc; Sdk = $(if ($sdk) { $sdk.Name } else { 'unknown' }) }
}
