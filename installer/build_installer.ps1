$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot
try {
    Write-Host "Building optimized release binary..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }

    $IsccCandidates = @(
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    )
    $Iscc = $IsccCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1

    $MakeNsis = "C:\Program Files (x86)\NSIS\makensis.exe"
    if (-not (Test-Path $MakeNsis)) {
        $cmd = Get-Command makensis.exe -ErrorAction SilentlyContinue
        if ($cmd) {
            $MakeNsis = $cmd.Source
        } else {
            $MakeNsis = $null
        }
    }

    if ($Iscc) {
        Write-Host "Packaging Windows installer with Inno Setup 6..." -ForegroundColor Cyan
        # Build to a non-OneDrive temp folder first so OneDrive/antivirus sync doesn't lock Setup.exe during icon updates.
        $TmpOut = Join-Path $env:TEMP "lipi_installer_out"
        New-Item -ItemType Directory -Force -Path $TmpOut | Out-Null
        & $Iscc "/O$TmpOut" (Join-Path $PSScriptRoot "lipi_pdf_editor.iss")
        if ($LASTEXITCODE -ne 0) {
            throw "ISCC failed with exit code $LASTEXITCODE"
        }
        Copy-Item -Force (Join-Path $TmpOut "LipiPDFEditor-Setup-1.0.5.exe") (Join-Path $PSScriptRoot "LipiPDFEditor-Setup-1.0.5.exe")
    } elseif ($MakeNsis) {
        Write-Host "Packaging Windows installer with NSIS..." -ForegroundColor Cyan
        & $MakeNsis (Join-Path $PSScriptRoot "lipi_pdf_editor.nsi")
        if ($LASTEXITCODE -ne 0) {
            throw "makensis failed with exit code $LASTEXITCODE"
        }
    } else {
        throw "Neither Inno Setup 6 (ISCC.exe) nor NSIS (makensis.exe) was found."
    }

    $OutExe = Join-Path $PSScriptRoot "LipiPDFEditor-Setup-1.0.5.exe"
    $SizeMB = [math]::Round((Get-Item $OutExe).Length / 1MB, 2)
    Write-Host "Built installer: $OutExe ($SizeMB MB)" -ForegroundColor Green
} finally {
    Pop-Location
}
