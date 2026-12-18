$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root

Write-Host "[1/3] Building Synthism release binary..."
cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[2/3] Building Windows x64 Setup installer..."
cargo build --release --manifest-path installer/Cargo.toml --target-dir target
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[3/3] Packaging dist/Synthism-0.3.0-x64-Setup.exe..."
New-Item -ItemType Directory -Force -Path "dist" | Out-Null
Copy-Item "target\release\synthism-setup.exe" -Destination "dist\Synthism-0.3.0-x64-Setup.exe" -Force

Pop-Location
Write-Host "Done! Installer created at dist\Synthism-0.3.0-x64-Setup.exe"
