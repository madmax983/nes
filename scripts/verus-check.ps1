# Verify every Verus proof file in crates/nes-proof/src (local Windows runs).
#
# CI runs the same check on Linux via scripts/verus-check.sh with a pinned
# Verus release (see the `verus` job in .github/workflows/ci.yml). Every
# `*.rs` file except lib.rs is a standalone Verus crate root, so new proofs
# are picked up without editing this script.
param(
    [string]$Verus = $env:VERUS
)

$ErrorActionPreference = "Stop"

$candidates = @($Verus, "verus", (Join-Path $env:USERPROFILE "verus\verus.exe")) | Where-Object { $_ }
$resolved = $null
foreach ($candidate in $candidates) {
    $cmd = Get-Command $candidate -ErrorAction SilentlyContinue
    if ($cmd) { $resolved = $cmd.Source; break }
}
if (-not $resolved) {
    Write-Error "Verus not found. Put verus on PATH, set VERUS, or pass -Verus <path>."
    exit 1
}

$repoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$proofFiles = Get-ChildItem (Join-Path $repoRoot "crates/nes-proof/src") -Filter *.rs |
    Where-Object { $_.Name -ne "lib.rs" } |
    Sort-Object Name

if ($proofFiles.Count -eq 0) {
    Write-Error "No proof files found in crates/nes-proof/src."
    exit 1
}

$failed = @()
foreach ($file in $proofFiles) {
    Write-Host "[verus] checking $($file.Name)"
    & $resolved $file.FullName
    if ($LASTEXITCODE -ne 0) { $failed += $file.Name }
}

if ($failed.Count -ne 0) {
    Write-Error "Verus failed on $($failed.Count) of $($proofFiles.Count) file(s): $($failed -join ', ')"
    exit 1
}

Write-Host "All $($proofFiles.Count) Verus proof files verified."
