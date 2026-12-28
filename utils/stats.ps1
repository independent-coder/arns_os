# ArnsOS Codebase & Build Artifact Statistics
$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot

function Count-RustLines([string]$Dir) {
    if (-not (Test-Path -LiteralPath $Dir)) { return @{ Files = 0; Lines = 0 } }
    $files = Get-ChildItem -LiteralPath $Dir -Filter *.rs -Recurse | Where-Object { $_.FullName -notmatch '\\target\\' }
    $lines = 0
    foreach ($f in $files) {
        $lines += (Get-Content -LiteralPath $f.FullName).Count
    }
    return @{ Files = $files.Count; Lines = $lines }
}

$kernelStats = Count-RustLines (Join-Path $RepoRoot "kernel\src")
$runnerStats = Count-RustLines (Join-Path $RepoRoot "src")

$crateDirs = Get-ChildItem -LiteralPath (Join-Path $RepoRoot "crates") -Directory | Sort-Object Name
$crateTotalFiles = 0
$crateTotalLines = 0

Write-Host "`n=== ArnsOS Codebase Statistics ===" -ForegroundColor Cyan
Write-Host ("  {0,-24} {1,6} files   {2,8} lines" -f "kernel/src", $kernelStats.Files, $kernelStats.Lines) -ForegroundColor White
Write-Host ("  {0,-24} {1,6} files   {2,8} lines" -f "src (QEMU runner)", $runnerStats.Files, $runnerStats.Lines) -ForegroundColor White
Write-Host "  ---------------------------------------------" -ForegroundColor DarkGray

foreach ($cd in $crateDirs) {
    $st = Count-RustLines $cd.FullName
    $crateTotalFiles += $st.Files
    $crateTotalLines += $st.Lines
    Write-Host ("  {0,-24} {1,6} files   {2,8} lines" -f ("crates/" + $cd.Name), $st.Files, $st.Lines)
}

$grandFiles = $kernelStats.Files + $runnerStats.Files + $crateTotalFiles
$grandLines = $kernelStats.Lines + $runnerStats.Lines + $crateTotalLines

Write-Host "  =============================================" -ForegroundColor Cyan
Write-Host ("  {0,-24} {1,6} files   {2,8} lines (100% Pure Rust, 0% C)" -f "TOTAL", $grandFiles, $grandLines) -ForegroundColor Green

$distDir = Join-Path $RepoRoot "dist"
if (Test-Path -LiteralPath $distDir) {
    $imgs = Get-ChildItem -LiteralPath $distDir -Filter *.img -ErrorAction SilentlyContinue
    if ($imgs) {
        Write-Host "`n=== Bootable Images (dist/) ===" -ForegroundColor Cyan
        foreach ($img in $imgs) {
            $mb = [math]::Round($img.Length / (1024 * 1024), 2)
            Write-Host ("  {0,-24} {1,8} MiB" -f $img.Name, $mb)
        }
    }
}
Write-Host ""
