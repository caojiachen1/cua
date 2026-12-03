# package.ps1 — build the shipping binaries and pack them into release\cua-<version>-win64.zip
#
# install.ps1 consumes this archive (or downloads the matching GitHub release
# asset) so a fresh clone installs without a Rust toolchain. Run this after any
# code change:
#
#     powershell -ExecutionPolicy Bypass -File package.ps1
#
# release/ is ignored by git. Upload the resulting zip to the GitHub release for
# the version tag; do not commit it.
# The zip is used rather than the raw exe because cua-core.exe is ~108 MB and
# GitHub rejects any single file over 100 MB; the deflated archive is ~62 MB.
# cua.exe itself is a small launcher that forwards to the resident host.
param([switch]$SkipBuild, [switch]$Cuda, [switch]$Autotune)
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
if (-not $root) { $root = Split-Path -Parent $MyInvocation.MyCommand.Path }

$version = (Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$stamp = (Get-Date).ToUniversalTime().ToString("yyyyMMddTHHmmssZ")
$zipName = "cua-$version-win64.zip"
$release = Join-Path $root "release"
$stage = Join-Path $root "target\package-stage"

if (-not $SkipBuild) {
    Write-Host "== [1/4] cargo build --release" -ForegroundColor Cyan
    # A resident host, preview overlay, perception service or browser daemon
    # locks one of the old binaries on Windows.
    if (Test-Path "$root\bin\cua.exe") {
        # Native stderr becomes a terminating error under $ErrorActionPreference
        # = "Stop" (the CLI warns about full mode on every command), so the
        # stop sequence runs with the preference relaxed.
        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = "SilentlyContinue"
        & "$root\bin\cua.exe" daemon stop 2>&1 | Out-Null
        & "$root\bin\cua.exe" host stop 2>&1 | Out-Null
        & "$root\bin\cua.exe" preview stop 2>&1 | Out-Null
        & "$root\bin\cua.exe" perception serve --stop 2>&1 | Out-Null
        & "$root\bin\cua.exe" browser stop 2>&1 | Out-Null
        $ErrorActionPreference = $prevEap
    }
    $features = @()
    if ($Cuda) { $features += "cuda" }
    if ($Autotune) { $features += "autotune" }
    Push-Location $root
    $env:GPUI_FXC_PATH = $env:GPUI_FXC_PATH
    if ($features.Count -gt 0) {
        cargo build --release --bin cua --bin cua-lite --bin cua-settings --bin testpad ("--features=" + ($features -join ","))
    } else {
        cargo build --release --bin cua --bin cua-lite --bin cua-settings --bin testpad
    }
    if ($LASTEXITCODE -ne 0) { Pop-Location; throw "cargo build failed" }
    cargo build --release -p cua-rdp-viewer
    if ($LASTEXITCODE -ne 0) { Pop-Location; throw "cargo build failed (cua-rdp-viewer)" }
    Pop-Location

    Write-Host "== [2/4] build child-session host" -ForegroundColor Cyan
    $hostProj = Join-Path $root "tools\session-host\CuaSessionHost.csproj"
    if ((Test-Path $hostProj) -and (Get-Command dotnet -ErrorAction SilentlyContinue)) {
        & dotnet build $hostProj -c Release -o (Join-Path $root "target\session-host") | Out-Host
        if ($LASTEXITCODE -ne 0) {
            Write-Host "   warning: child-session host build failed; cua session will be unavailable" -ForegroundColor Yellow
        }
    } elseif (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) {
        Write-Host "   warning: dotnet SDK not found; cua session will be unavailable" -ForegroundColor Yellow
    }
} else {
    Write-Host "== [1/4] skipping build (-SkipBuild)" -ForegroundColor DarkGray
}

Write-Host "== [3/4] stage files" -ForegroundColor Cyan
# A broken extension script ships silently (the shield just never appears), so
# refuse to pack one. The CSS lives in a JS template literal — a stray backtick
# in a comment closes it early and breaks the whole content script.
if (Get-Command node -ErrorAction SilentlyContinue) {
    & node (Join-Path $root "scripts\check-extension.mjs")
    if ($LASTEXITCODE -ne 0) { throw "extension scripts do not parse; fix them before packing" }
} else {
    Write-Host "   warning: node not found; skipped extension syntax check" -ForegroundColor Yellow
}
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$required = @("cua-lite.exe", "cua.exe", "cua-settings.exe", "testpad.exe")
foreach ($name in $required) {
    $src = Join-Path "$root\target\release" $name
    if (-not (Test-Path $src)) { throw "missing build output: $src" }
}
# Ship the small launcher as cua.exe and the real CLI as cua-core.exe. This
# keeps `cua help`/cold fallback fully functional while ordinary commands use
# the resident host without loading the ~100 MB core binary.
Copy-Item (Join-Path "$root\target\release" "cua-lite.exe") (Join-Path $stage "cua.exe") -Force
Copy-Item (Join-Path "$root\target\release" "cua.exe") (Join-Path $stage "cua-core.exe") -Force
# the native viewer launches the child-session agent from cua-agent.exe beside
# itself, so the archive must carry it too (same image as cua-core.exe)
Copy-Item (Join-Path "$root\target\release" "cua.exe") (Join-Path $stage "cua-agent.exe") -Force
Copy-Item (Join-Path "$root\target\release" "cua-settings.exe") (Join-Path $stage "cua-settings.exe") -Force
Copy-Item (Join-Path "$root\target\release" "testpad.exe") (Join-Path $stage "testpad.exe") -Force
# optional companions
$hostExe = Join-Path $root "target\session-host\cua-session-host.exe"
if (Test-Path $hostExe) { Copy-Item $hostExe (Join-Path $stage "cua-session-host.exe") -Force }
$hostCfg = Join-Path $root "target\session-host\cua-session-host.exe.config"
if (Test-Path $hostCfg) { Copy-Item $hostCfg (Join-Path $stage "cua-session-host.exe.config") -Force }
$viewerExe = Join-Path $root "target\release\cua-rdp-viewer.exe"
if (Test-Path $viewerExe) { Copy-Item $viewerExe (Join-Path $stage "cua-rdp-viewer.exe") -Force }
# Python SDK + embeddable interpreter used by `cua python`; cua settings can
# switch the runtime to PATH or a chosen directory.
$pythonSdk = Join-Path $root "python"
if (Test-Path $pythonSdk) {
    Copy-Item $pythonSdk (Join-Path $stage "python") -Recurse -Force
}
foreach ($dll in @("DirectML.dll", "onnxruntime.dll")) {
    $src = Join-Path "$root\target\release" $dll
    if (Test-Path $src) { Copy-Item $src (Join-Path $stage $dll) -Force }
}
if (Test-Path "$root\tools\vnc\tvnserver.exe") {
    New-Item -ItemType Directory -Force -Path (Join-Path $stage "vnc") | Out-Null
    Copy-Item "$root\tools\vnc\*" (Join-Path $stage "vnc\") -Force
}
# a manifest so install.ps1 can verify what it unpacked and when it was built
@{
    version = $version
    built_at = $stamp
    files = @(Get-ChildItem $stage -Recurse -File | Where-Object { $_.Name -ne "manifest.json" } | ForEach-Object {
        $rel = $_.FullName.Substring($stage.Length + 1)
        [ordered]@{
            path = $rel
            bytes = $_.Length
            sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLowerInvariant()
        }
    })
} | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $stage "manifest.json") -Encoding UTF8

Write-Host "== [4/4] compress" -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $release | Out-Null
$zipPath = Join-Path $release $zipName
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zipPath -CompressionLevel Optimal
$mb = [math]::Round((Get-Item $zipPath).Length / 1MB, 1)
Write-Host ""
Write-Host ("Packed {0} ({1} MB)" -f $zipPath, $mb) -ForegroundColor Green
Write-Host "Upload it to the GitHub release for the version tag:" -ForegroundColor Green
Write-Host ("  gh release upload v{0} `"{1}`" --clobber" -f $version, $zipPath)
