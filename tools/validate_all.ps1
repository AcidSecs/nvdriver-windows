# One-command offline validation gate for nvdriver-windows.
# Mirrors `nvdriver/tools/validate_all.sh`.
# -SkipChecks skips gates 1 to 4 (fmt, clippy, tests) for a quick local rebuild; run the full gate
# before opening a pull request.
param(
    [switch]$SkipChecks
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot

function Invoke-Step {
    param(
        [string]$Name,
        [scriptblock]$Action
    )
    Write-Output "=== [GATE] $Name ==="
    & $Action
    if ($LASTEXITCODE -ne 0) {
        throw "Validation step '$Name' failed with exit code $LASTEXITCODE"
    }
}

Push-Location $RepoRoot
try {
    if (-not $SkipChecks) {
        Invoke-Step "1/6 cargo fmt --check (workspace)" {
            cargo fmt --all -- --check
        }

        Invoke-Step "2/6 cargo fmt --check (kernel-wddm)" {
            cargo fmt --manifest-path (Join-Path $RepoRoot "kernel-wddm\Cargo.toml") --all -- --check
        }

        Invoke-Step "3/6 cargo clippy -D warnings (workspace)" {
            cargo clippy --workspace --all-targets -- -D warnings
        }

        Invoke-Step "4/6 cargo test (workspace: nv-win-abi + nv-win-core)" {
            cargo test --workspace
        }
    } else {
        Write-Output "=== [GATE] 1/6 .. 4/6 skipped (-SkipChecks) ==="
    }

    Invoke-Step "5/6 build pure-Rust WDDM .sys (kernel-wddm)" {
        powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $RepoRoot "tools\build_sys.ps1")
    }

    Invoke-Step "6/6 PE32+ kernel hygiene gate + gate self-tests" {
        python (Join-Path $RepoRoot "tools\check_kernel_module.py") (Join-Path $RepoRoot "target\wddm\nvdriver_wddm.sys")
        if ($LASTEXITCODE -ne 0) { return }
        python (Join-Path $RepoRoot "tests\kernel-module-gate\test_pe_gate_cases.py") -v
    }

    if ($SkipChecks) {
        Write-Output "=== GATES 5/6 AND 6/6 PASSED (1/6 .. 4/6 skipped) ==="
    } else {
        Write-Output "=== ALL 6/6 VALIDATION GATES PASSED ==="
    }
} finally {
    Pop-Location
}
