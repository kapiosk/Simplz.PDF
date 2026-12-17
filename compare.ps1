param(
    [string]$Baseline = "python",
    [string]$Candidate = "rust",
    [string]$Context = "desktop-linux"
)

$ErrorActionPreference = "Stop"

### Compares two benchmark reports from tests/results (written by test.ps1 -Bench)
### and writes tests/results/comparison.md.
# .\compare.ps1

$results = Join-Path $PSScriptRoot "tests/results"

docker --context $Context run --rm -v "${results}:/results" simplz-pdf-harness:local `
    python bench/compare.py "/results/$Baseline.json" "/results/$Candidate.json" /results/comparison.md

if ($LASTEXITCODE -ne 0) { throw "compare failed" }
