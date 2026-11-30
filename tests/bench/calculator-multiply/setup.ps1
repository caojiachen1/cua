$ErrorActionPreference = "Stop"
$cua = if ($env:CUA_EXE) { $env:CUA_EXE } else { "cua" }

& $cua launch --aumid "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App" --brief 2>$null | Out-Null
$target = $null
for ($i = 0; $i -lt 60; $i++) {
    $apps = & $cua apps --brief 2>$null | ConvertFrom-Json
    $target = $apps.windows | Where-Object {
        $_.visible -and -not $_.minimized -and $_.rect[2] -gt 100 -and
        ($_.title -match '计算器|Calculator' -or $_.class -eq 'ApplicationFrameWindow')
    } | Select-Object -First 1
    if ($target) { break }
    Start-Sleep -Milliseconds 250
}
if (-not $target) { Write-Error "Calculator window did not appear"; exit 1 }
# Hand the handle to oracle/evaluate so they do not depend on a localized title.
Set-Content -Path (Join-Path $env:CUA_BENCH_RUN "window.txt") -Value $target.hwnd -Encoding ascii
exit 0
