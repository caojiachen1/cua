# Shared by source installs and packaging. GPUI only searches PATH and a
# single default SDK location. Respect explicit overrides and portable SDKs.
function Initialize-CuaWindowsSdk {
    if ($env:GPUI_FXC_PATH -or (Get-Command fxc.exe -ErrorAction SilentlyContinue)) { return }
    $kits = Get-ItemPropertyValue -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -Name KitsRoot10 -ErrorAction SilentlyContinue
    foreach ($sdk in @($env:WindowsSdkDir, $kits)) {
        if (-not $sdk) { continue }
        $fxc = Get-ChildItem -Path (Join-Path $sdk 'bin\*\x64\fxc.exe') -File -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1
        if ($fxc) {
            $env:GPUI_FXC_PATH = $fxc.FullName
            return
        }
    }
}

function Test-CuaBuildOutputs([string]$Directory) {
    foreach ($name in @('cua.exe', 'cua-lite.exe', 'cua-rdp-viewer.exe', 'cua-settings.exe', 'testpad.exe')) {
        $file = Join-Path $Directory $name
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing build output $file" }
    }
    foreach ($name in @('DirectML.dll', 'onnxruntime.dll')) {
        $file = Join-Path $Directory $name
        # FileInfo.Length on a DLL symlink can be zero even for a valid target.
        if (Test-Path -LiteralPath $file) {
            $stream = [System.IO.File]::OpenRead($file)
            try {
                if ($stream.Length -eq 0) { throw "Empty runtime DLL $file. Repair the ort cache and rebuild." }
            } finally {
                $stream.Dispose()
            }
        }
    }
}
