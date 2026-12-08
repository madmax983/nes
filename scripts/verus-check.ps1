$ErrorActionPreference = "Stop"

$verus = "verus"

try {
    Get-Command $verus -ErrorAction Stop > $null
} catch {
    Write-Host "Verus not found, skipping checks."
    exit 0
}

$repoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$proofFiles = @(
    (Join-Path $repoRoot "crates/nes-proof/src/cpu_model.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/status_flags.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/cpu_opcode_subset.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/bus_map.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/mapper_nrom_uxrom.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/mapper_mmc1.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/ppu_addr.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/bounded_read.rs"),
    (Join-Path $repoRoot "crates/nes-proof/src/macro_budget.rs")
)

foreach ($file in $proofFiles) {
    Write-Host "[verus] checking $file"
    & $verus $file
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
}

Write-Host "All Verus checks passed."
