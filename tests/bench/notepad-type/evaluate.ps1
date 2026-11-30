$ErrorActionPreference = "Stop"
$cua = if ($env:CUA_EXE) { $env:CUA_EXE } else { "cua" }

$state = & $cua state --window Notepad --brief --no-shot 2>$null | ConvertFrom-Json
if (-not $state) { Write-Output '{"reward": 0.0}'; exit 0 }
$hits = @($state.nodes | Where-Object {
    ($_.value -like "*cua bench*") -or ($_.name -like "*cua bench*")
}).Count
if ($hits -gt 0) {
    Write-Output '{"reward": 1.0}'
} else {
    Write-Output '{"reward": 0.0}'
}
exit 0
