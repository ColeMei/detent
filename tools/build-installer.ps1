# Builds the release binaries and the per-user installer (installer\detent.iss) into
# target\installer\Detent-Setup-<version>.exe.
#   powershell -File tools\build-installer.ps1
# Needs Inno Setup 6 (winget install JRSoftware.InnoSetup --scope user).
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path" }

$iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe") |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 not found: winget install JRSoftware.InnoSetup --scope user' }

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value

# A running Detent keeps its release executables open; move those aside so the linker can
# write new ones (the running copy keeps working from the moved file).
$names = 'detent-agent.exe', 'detent_agent.exe', 'detent-gui.exe', 'detent_gui.exe', 'detent.exe'
foreach ($f in Get-ChildItem target\release -Recurse -File -Include $names -ErrorAction SilentlyContinue) {
    try { [IO.File]::Open($f.FullName, 'Open', 'ReadWrite', 'None').Close() }
    catch { Move-Item $f.FullName ($f.FullName -replace '\.exe$', ".old$(Get-Random).exe") }
}

# Shipped binaries must not carry this machine's paths (user folder, checkout): rewrite source
# paths in panic locations and debug info, and keep only the file name of the .pdb.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { "$env:USERPROFILE\.rustup" }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$((Get-Location).Path)=/detent",
    "--remap-path-prefix=$cargoHome=/cargo",
    "--remap-path-prefix=$rustupHome=/rustup",
    '-Clink-arg=/PDBALTPATH:%_PDB%'
) -join [char]0x1f

Write-Host "== cargo build --release" -ForegroundColor Cyan
cmd /c "cargo build --release -p detent-agent -p detent-gui -p detent 2>&1"
if ($LASTEXITCODE -ne 0) { Write-Host 'FAILED: build' -ForegroundColor Red; exit $LASTEXITCODE }

# Fail if a local path survived anyway.
$leak = @($env:USERNAME, (Get-Location).Path) | ForEach-Object { [regex]::Escape($_) }
foreach ($exe in 'detent-agent.exe', 'detent-gui.exe', 'detent.exe') {
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("target\release\$exe"))
    foreach ($l in $leak) { if ($text -match $l) { Write-Host "FAILED: $exe contains a local path" -ForegroundColor Red; exit 1 } }
}

Write-Host "== third-party notices and licence texts" -ForegroundColor Cyan
& (Join-Path $PSScriptRoot 'third-party.ps1')

Write-Host "== ISCC $version" -ForegroundColor Cyan
& $iscc /Q "/DAppVersion=$version" installer\detent.iss
if ($LASTEXITCODE -ne 0) { Write-Host 'FAILED: installer' -ForegroundColor Red; exit $LASTEXITCODE }
Get-Item "target\installer\Detent-Setup-$version.exe" | ForEach-Object { "{0} ({1:N1} MB)" -f $_.FullName, ($_.Length / 1MB) }
