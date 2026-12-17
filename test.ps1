param(
    [ValidateSet("python", "rust")]
    [string]$Impl = "python",
    [switch]$Bench,
    [switch]$NoTests,
    [switch]$SkipBuild,
    [int]$Seconds = 10,
    [string]$Only = "",
    [string]$Context = "desktop-linux"
)

$ErrorActionPreference = "Stop"

### Runs the contract tests and, with -Bench, the load benchmark against one
### implementation, all in containers. Results land in tests/results.
# .\test.ps1                      # Python: build, contract tests
# .\test.ps1 -Impl rust -Bench    # Rust: build, contract tests, benchmark
# .\test.ps1 -Impl rust -Bench -NoTests -SkipBuild -Seconds 20
# .\test.ps1 -Compare             # see compare.ps1

$root = $PSScriptRoot
$compose = Join-Path $root "tests/compose.yml"
$image = "simplz-pdf:$Impl"
$buildContext = if ($Impl -eq "rust") { Join-Path $root "rust" } else { $root }

$env:TARGET_IMAGE = $image
$env:HARNESS_PROJECT = "simplz-harness-$Impl"
$env:BENCH_LABEL = $Impl
$env:BENCH_SECONDS = "$Seconds"
$env:BENCH_ONLY = $Only

### Docker writes progress to stderr. Windows PowerShell turns that into errors
### when output is redirected, so judge docker by its exit code only.
function Invoke-Docker {
    $ErrorActionPreference = "Continue"
    docker --context $Context @args
    if ($LASTEXITCODE -ne 0) { throw "docker $($args -join ' ') failed ($LASTEXITCODE)" }
}

function Invoke-DockerQuiet {
    $ErrorActionPreference = "Continue"
    docker --context $Context @args 2>&1 | Out-Null
}

New-Item -ItemType Directory -Force (Join-Path $root "tests/results") | Out-Null

if (-not $SkipBuild) {
    Write-Host "Building $image from $buildContext..." -ForegroundColor Yellow
    Invoke-Docker build -t $image $buildContext
}

Write-Host "Building harness image..." -ForegroundColor Yellow
Invoke-Docker compose -f $compose build fixtures

$failed = $false
try {
    Invoke-Docker compose -f $compose up -d fixtures target

    if (-not $NoTests) {
        Write-Host "Running contract tests against $Impl..." -ForegroundColor Cyan
        try { Invoke-Docker compose -f $compose run --rm tests; Write-Host "Contract tests passed for $Impl" -ForegroundColor Green }
        catch { $failed = $true; Write-Host "Contract tests FAILED for $Impl" -ForegroundColor Red }
    }

    if ($Bench) {
        Write-Host "Benchmarking $Impl ($Seconds s per scenario)..." -ForegroundColor Cyan
        Invoke-Docker compose -f $compose run --rm bench
    }
}
finally {
    if ($failed) { Invoke-Docker compose -f $compose logs --tail 80 target }
    Invoke-DockerQuiet compose -f $compose down --remove-orphans
}

if ($failed) { exit 1 }
