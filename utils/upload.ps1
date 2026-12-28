# Upload any local file or directory (recursively) into a running ArnsOS QEMU instance via FTP (127.0.0.1:2121)
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$LocalPath,
    [Parameter(Position = 1)]
    [string]$RemoteName = "",
    [string]$Extensions = "",
    [int]$Port = 2121
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $LocalPath)) {
    Write-Host "Error: path not found: $LocalPath" -ForegroundColor Red
    exit 1
}

$item = Get-Item -LiteralPath $LocalPath
if ([string]::IsNullOrWhiteSpace($RemoteName)) {
    $RemoteName = $item.Name
}
$RemoteName = $RemoteName.Trim('/')

if ($item.PSIsContainer) {
    $rootFull = $item.FullName.TrimEnd('\', '/')
    $files = Get-ChildItem -LiteralPath $rootFull -Recurse -File
    if (-not [string]::IsNullOrWhiteSpace($Extensions)) {
        $extSet = $Extensions.Split(',') | ForEach-Object { $_.Trim().ToLower() }
        $files = $files | Where-Object { $extSet -contains $_.Extension.ToLower() }
    }
    $total = @($files).Count
    if ($total -eq 0) {
        Write-Host "No matching files found in '$rootFull'." -ForegroundColor Yellow
        exit 0
    }
    $totalMB = [math]::Round((($files | Measure-Object -Property Length -Sum).Sum) / 1MB, 2)
    Write-Host "Uploading directory '$rootFull' ($total files, $totalMB MiB) -> ftp://127.0.0.1:$Port/$RemoteName/ ..." -ForegroundColor Cyan

    $idx = 0
    $failed = 0
    foreach ($f in $files) {
        $idx++
        $rel = $f.FullName.Substring($rootFull.Length + 1).Replace('\', '/')
        $dest = "$RemoteName/$rel"
        $url = "ftp://127.0.0.1:$Port/$dest"
        $kb = [math]::Round($f.Length / 1024, 1)
        Write-Host "[$idx/$total] $dest ($kb KiB)" -ForegroundColor DarkGray
        $ok = $false
        for ($try = 1; $try -le 3; $try++) {
            curl.exe -sS --connect-timeout 15 --ftp-create-dirs -T $f.FullName $url --ftp-pasv --disable-epsv
            if ($LASTEXITCODE -eq 0) {
                $ok = $true
                break
            }
            if ($try -lt 3) {
                Write-Host "  retry $try/2 for $dest (exit $LASTEXITCODE)..." -ForegroundColor Yellow
                Start-Sleep -Seconds 2
            }
        }
        if (-not $ok) {
            Write-Host "  WARN: failed to upload $dest (exit $LASTEXITCODE)" -ForegroundColor Yellow
            $failed++
        }
    }
    if ($failed -eq 0) {
        Write-Host "Done! Uploaded $total files to '$RemoteName/' (run 'sync' in ArnsOS to persist)." -ForegroundColor Green
    } else {
        Write-Host "Finished with $failed failures out of $total files." -ForegroundColor Yellow
    }
} else {
    $url = "ftp://127.0.0.1:$Port/$RemoteName"
    Write-Host "Uploading '$($item.FullName)' ($([math]::Round($item.Length / 1024, 1)) KiB) -> $url ..." -ForegroundColor Cyan

    curl.exe --ftp-create-dirs -T $item.FullName $url --ftp-pasv --disable-epsv
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Upload failed (exit $LASTEXITCODE). Make sure ArnsOS is at the 'arns>' prompt with ftpd running." -ForegroundColor Red
        exit $LASTEXITCODE
    }

    Write-Host "Done! Uploaded as '$RemoteName' in ArnsFS (run 'sync' in ArnsOS to persist immediately)." -ForegroundColor Green
}
