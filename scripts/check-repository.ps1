<#
.SYNOPSIS
    Looks for private data, programs, and large files in the Git repository, including its
    whole history. Run it before sharing the repository or tagging a release.
.DESCRIPTION
    Finds Windows user folders, email addresses, this computer's name, key material, and file
    types that do not belong in the repository. It cannot recognise other private content, such
    as names in prose or what an image shows. Exit codes: 0 nothing found, 1 something found.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$root = git -C $PSScriptRoot rev-parse --show-toplevel
if ($LASTEXITCODE -ne 0) { throw 'This is not a Git repository.' }
$revisions = @(git -C $root rev-list --all)
if ($revisions.Count -eq 0) { throw 'The repository has no commits.' }
$found = @()

# Invented names used in tests and examples.
$people = 'Alice|Analyst|me|someone|YourName'
# Addresses that nobody can receive mail at are not private: example.*, *.invalid, GitHub's no-reply.
$patterns = [ordered]@{
    'user folder'   = "[A-Za-z]:[\\/]+Users[\\/]+(?!(?:$people)\b)[A-Za-z0-9]"
    'email address' = '[A-Za-z0-9._%+-]+@(?!example\.|users\.noreply\.github\.com\b|[A-Za-z0-9.-]*\.invalid\b)[A-Za-z0-9-]+\.[A-Za-z]{2,}'
    'private key'   = '-----BEGIN [A-Z ]*PRIVATE KEY'
}
if ($env:COMPUTERNAME -and $env:COMPUTERNAME.Length -ge 4) { $patterns['computer name'] = '(?i)\b' + [regex]::Escape($env:COMPUTERNAME) + '\b' }
foreach ($what in $patterns.Keys) {
    # Names and line numbers only, so that this report does not repeat the private text.
    # The licence texts of the libraries name their authors with addresses, and must do so.
    $paths = @('.') + @(if ($what -eq 'email address') { ':(exclude)THIRD-PARTY-NOTICES.txt', ':(exclude)public/THIRD-PARTY-NOTICES.txt' })
    $hits = @(git -C $root grep -a -n -P -o -e $patterns[$what] @revisions -- @paths)
    if ($LASTEXITCODE -gt 1) { throw "git grep failed for: $what" }
    $found += @($hits | ForEach-Object { ($_ -split ':', 4)[1, 2] -join ':' } | Select-Object -Unique | ForEach-Object { "${what}: $_" })
}

$allowed = '\.(rs|toml|lock|slint|md|txt|ps1|psm1|png|gif|html|css|js|mjs|py|yml|patch)$|(^|/)\.git(ignore|attributes)$'
foreach ($line in @(git -C $root rev-list --all --objects | git -C $root cat-file '--batch-check=%(objecttype) %(objectsize) %(rest)')) {
    $type, $size, $name = $line -split ' ', 3
    if ($type -ne 'blob') { continue }
    if ($name -notmatch $allowed) { $found += "unexpected file type: $name" }
    if ([long]$size -gt 1MB) { $found += "larger than 1 MB: $name" }
}
foreach ($id in @(git -C $root log --all --format='%an <%ae>%n%cn <%ce>' | Select-Object -Unique)) { Write-Host "AUTHOR   : $id" }
foreach ($f in $found | Select-Object -Unique) { Write-Host "FOUND    : $f" -ForegroundColor Yellow }
if ($found.Count -gt 0) { exit 1 }
Write-Host "CHECKED  : $($revisions.Count) commits, nothing private found by these rules"
exit 0
