$ErrorActionPreference = "Stop"
$cua = if ($env:CUA_EXE) { $env:CUA_EXE } else { "cua" }

& $cua launch --exe notepad.exe --brief 2>$null | Out-Null
$ready = $false
for ($i = 0; $i -lt 40; $i++) {
    & $cua state --window Notepad --brief --no-shot 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { $ready = $true; break }
    Start-Sleep -Milliseconds 250
}
if (-not $ready) { Write-Error "Notepad window did not appear"; exit 1 }
exit 0
