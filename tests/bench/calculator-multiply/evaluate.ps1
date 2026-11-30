$ErrorActionPreference = "Stop"
$cua = if ($env:CUA_EXE) { $env:CUA_EXE } else { "cua" }
$w = (Get-Content (Join-Path $env:CUA_BENCH_RUN "window.txt") -Raw).Trim()

$state = & $cua state --window $w --brief --no-shot 2>$null | ConvertFrom-Json
if (-not $state) { Write-Output '{"reward": 0.0}'; exit 0 }
$hits = @($state.nodes | Where-Object { $_.name -match '\b42\b' -or $_.value -match '\b42\b' }).Count
if ($hits -gt 0) {
    Write-Output '{"reward": 1.0}'
} else {
    Write-Output '{"reward": 0.0}'
}
exit 0
