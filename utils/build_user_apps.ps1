# Build all Ring 3 ELF64 user applications under crates/arns_sdk/examples/*
param(
    [switch]$Upload
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$env:PATH = "$env:USERPROFILE\.rustup\toolchains\nightly-x86_64-pc-windows-msvc\bin;$env:PATH"

$examplesDir = Join-Path $RepoRoot "crates\arns_sdk\examples"
$apps = Get-ChildItem -LiteralPath $examplesDir -Directory

Write-Host "`n=== Building $($apps.Count) ArnsOS Ring 3 ELF64 Apps ===" -ForegroundColor Cyan

foreach ($app in $apps) {
    $name = $app.Name
    Write-Host "-> Building $name ..." -ForegroundColor Yellow
    Push-Location -LiteralPath $app.FullName
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) {
            Write-Host "FAIL: $name" -ForegroundColor Red
            exit 1
        }
        $binPath = Join-Path $app.FullName "target\x86_64-unknown-none\release\$name"
        $elfPath = Join-Path $app.FullName "$name.elf"
        Copy-Item -LiteralPath $binPath -Destination $elfPath -Force
        $kb = [math]::Round((Get-Item -LiteralPath $elfPath).Length / 1024, 1)
        Write-Host "   OK: $name.elf ($kb KiB)" -ForegroundColor Green

        if ($Upload) {
            & (Join-Path $PSScriptRoot "upload.ps1") -LocalPath $elfPath -RemoteName "$name.elf"
        }
    } finally {
        Pop-Location
    }
}

Write-Host "`n=== All Ring 3 ELF64 Apps Built Successfully ===" -ForegroundColor Green
