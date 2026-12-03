# release.ps1 — prepare or publish the next cua release.
#
# Default: compute the next patch version, build release\cua-<version>-win64.zip,
# and print the exact git/gh commands. Use -Publish to commit the version bump,
# tag it, push, and create the GitHub release with the zip attached.
param(
    [switch]$SkipBuild,
    [switch]$Publish
)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
if (-not $root) { $root = Split-Path -Parent $MyInvocation.MyCommand.Path }
$root = Split-Path -Parent $root

$cargo = Join-Path $root "Cargo.toml"
$current = (Select-String -Path $cargo -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$latestTag = $null
$tags = git -C $root tag --list 'v*' --sort=-v:refname
if ($LASTEXITCODE -eq 0 -and $tags) { $latestTag = @($tags)[0] }

$next = $current
if ($latestTag -and $latestTag -match '^v(\d+)\.(\d+)\.(\d+)$') {
    $next = "$($Matches[1]).$($Matches[2]).$([int]$Matches[3] + 1)"
}
if ($next -ne $current) {
    $raw = Get-Content -LiteralPath $cargo -Raw
    $raw = $raw -replace '(?m)^version\s*=\s*"[^"]+"', "version = `"$next`""
    Set-Content -LiteralPath $cargo -Value $raw -NoNewline -Encoding utf8
}

$zip = Join-Path $root "release\cua-$next-win64.zip"
if (-not $SkipBuild) {
    & (Join-Path $root "package.ps1")
    if ($LASTEXITCODE -ne 0) { throw "package.ps1 failed" }
}
if (-not (Test-Path -LiteralPath $zip)) { throw "missing release archive: $zip" }

Write-Host ""
Write-Host ("Release v{0}" -f $next) -ForegroundColor Green
Write-Host ("  {0}" -f $zip)
Write-Host ""
Write-Host "Manual steps:" -ForegroundColor Cyan
Write-Host "  git add Cargo.toml Cargo.lock"
Write-Host ("  git commit -m `"Release v{0}`"" -f $next)
Write-Host ("  git tag -a v{0} -m `"v{0}`"" -f $next)
Write-Host "  git push origin main"
Write-Host ("  git push origin v{0}" -f $next)
Write-Host ("  gh release create v{0} `"{1}`" --title `"cua v{0}`" --notes `"cua v{0}`"" -f $next, $zip)

if ($Publish) {
    git -C $root add Cargo.toml Cargo.lock
    $staged = git -C $root diff --cached --name-only
    if ($staged) {
        git -C $root commit -m "Release v$next"
        if ($LASTEXITCODE -ne 0) { throw "git commit failed" }
    }
    git -C $root tag -a "v$next" -m "v$next"
    if ($LASTEXITCODE -ne 0) { throw "git tag failed" }
    git -C $root push origin main
    if ($LASTEXITCODE -ne 0) { throw "git push main failed" }
    git -C $root push origin "v$next"
    if ($LASTEXITCODE -ne 0) { throw "git push tag failed" }
    gh release create "v$next" $zip --title "cua v$next" --notes "cua v$next"
    if ($LASTEXITCODE -ne 0) { throw "gh release create failed" }
}
