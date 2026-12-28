# ArnsOS Full Automated Test Runner (Host Crate Unit Tests + Headless QEMU Kernel Self-Test)
param(
    [switch]$SkipQemu
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$env:PATH = "$env:USERPROFILE\.rustup\toolchains\nightly-x86_64-pc-windows-msvc\bin;$env:PATH"

Push-Location $RepoRoot
try {
    $crates = @(
        "crates/arns_ui",
        "crates/arns_render",
        "crates/arns_codecs",
        "crates/arns_tts",
        "crates/arns_net",
        "crates/arns_css",
        "crates/arns_gb",
        "crates/arns_doom",
        "crates/arns_goldsrc",
        "crates/arns_cc",
        "crates/arns_ai",
        "crates/arns_app"
    )

    Write-Host "`n=== [1/2] Running Host Unit Tests across $($crates.Count) crates ===" -ForegroundColor Cyan
    foreach ($c in $crates) {
        Write-Host "-> Testing $c ..." -ForegroundColor Yellow
        cargo test --manifest-path "$c/Cargo.toml" --quiet
        if ($LASTEXITCODE -ne 0) {
            Write-Host "FAIL: $c" -ForegroundColor Red
            exit 1
        }
    }
    Write-Host "All $($crates.Count) crates PASSED!" -ForegroundColor Green

    if (-not $SkipQemu) {
        Write-Host "`n=== [2/2] Running Headless QEMU Kernel Self-Test ===" -ForegroundColor Cyan
        $env:ARNS_SELFTEST = "1"
        try {
            cargo run --release -- --selftest
            if ($LASTEXITCODE -ne 0) {
                Write-Host "FAIL: Kernel QEMU self-test failed (exit $LASTEXITCODE)" -ForegroundColor Red
                exit 1
            }
        } finally {
            Remove-Item Env:ARNS_SELFTEST -ErrorAction SilentlyContinue
        }
        Write-Host "QEMU Kernel Self-Test PASSED!" -ForegroundColor Green
    }

    Write-Host "`n=== ALL TESTS PASSED ===" -ForegroundColor Green
} finally {
    Pop-Location
}
