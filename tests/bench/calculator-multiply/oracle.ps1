$ErrorActionPreference = "Stop"
$cua = if ($env:CUA_EXE) { $env:CUA_EXE } else { "cua" }
$w = (Get-Content (Join-Path $env:CUA_BENCH_RUN "window.txt") -Raw).Trim()

& $cua activate --window $w --brief 2>$null | Out-Null
foreach ($k in @("6", "shift+8", "7", "enter")) {
    & $cua key --window $w --keys $k --brief 2>$null | Out-Null
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Start-Sleep -Milliseconds 120
}
exit 0
