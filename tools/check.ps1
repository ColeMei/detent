# Local "CI" for the root workspace: format, lint, test. Run before every commit.
#   powershell -File tools\check.ps1          # check only
#   powershell -File tools\check.ps1 -Fix     # apply rustfmt first
param([switch]$Fix)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path" }

function Step($name, [string[]]$cargoArgs) {
    Write-Host "== $name" -ForegroundColor Cyan
    # cmd /c keeps cargo's stderr progress from becoming a PowerShell error (Windows PowerShell 5).
    cmd /c "cargo $($cargoArgs -join ' ') 2>&1"
    if ($LASTEXITCODE -ne 0) { Write-Host "FAILED: $name" -ForegroundColor Red; exit $LASTEXITCODE }
}

if ($Fix) { Step 'fmt (apply)' @('fmt', '--all') }
Step 'fmt' @('fmt', '--all', '--check')
Step 'clippy' @('clippy', '--workspace', '--all-targets', '--', '-D', 'warnings')
Step 'test' @('test', '--workspace', '--quiet')
Write-Host 'All checks passed.' -ForegroundColor Green
