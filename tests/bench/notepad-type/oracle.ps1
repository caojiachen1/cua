$ErrorActionPreference = "Stop"
$cua = if ($env:CUA_EXE) { $env:CUA_EXE } else { "cua" }

& $cua type --window Notepad --background --text "cua bench" --brief 2>$null | Out-Null
exit $LASTEXITCODE
