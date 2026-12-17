param(
    [string]$Tag,
    [string]$Username,
    [SecureString]$Password,
    [switch]$SkipBuild,
    [ValidateSet("python", "rust")]
    [string]$Impl = "python",
    [switch]$Latest
)

$ErrorActionPreference = "Stop"

### Builds the Simplz.PDF image and pushes it to the private registry as :<Tag> and :latest.
### -Impl rust builds the Rust port in rust/ and tags it rust-<commit>; it moves :latest only with -Latest.
### Credentials: pass -Username / -Password, or set REGISTRY_USERNAME / REGISTRY_PASSWORD, or you will be prompted.
# .\build-push.ps1
# .\build-push.ps1 -Tag 1.4.0
# .\build-push.ps1 -SkipBuild
# .\build-push.ps1 -Impl rust

$registry = "dockerregistry.beluggaservices.com"
$localImage = "simplz-pdf:local"
$buildContext = if ($Impl -eq "rust") { Join-Path $PSScriptRoot "rust" } else { $PSScriptRoot }
$dockerfile = Join-Path $buildContext "Dockerfile"
$repository = "$registry/simplz-pdf"

if (-not $Tag) {
    $Tag = (git -C $PSScriptRoot rev-parse --short HEAD).Trim()

    if ($LASTEXITCODE -ne 0 -or -not $Tag) {
        throw "Could not determine the git commit for the image tag. Pass -Tag explicitly."
    }

    if ($Impl -eq "rust") { $Tag = "rust-$Tag" }
}

$tags = @($Tag)
if ($Impl -eq "python" -or $Latest) { $tags += "latest" }

if (-not $Username) { $Username = $env:REGISTRY_USERNAME }
if (-not $Username) { $Username = Read-Host "Registry username" }

if (-not $Password -and $env:REGISTRY_PASSWORD) {
    $Password = ConvertTo-SecureString $env:REGISTRY_PASSWORD -AsPlainText -Force
}
if (-not $Password) { $Password = Read-Host "Registry password" -AsSecureString }

if (-not $SkipBuild) {
    Write-Host "Building image locally..." -ForegroundColor Yellow

    docker build `
        -t $localImage `
        -f $dockerfile `
        $buildContext

    if ($LASTEXITCODE -ne 0) {
        throw "Local Docker build failed."
    }
}

Write-Host "Tagging $localImage as $(($tags | ForEach-Object { "$repository`:$_" }) -join ', ')..." -ForegroundColor Cyan

foreach ($t in $tags) {
    docker tag $localImage "$repository`:$t"

    if ($LASTEXITCODE -ne 0) {
        throw "Docker tag failed for $repository`:$t."
    }
}

Write-Host "Logging in to $registry as $Username..." -ForegroundColor Cyan

### The password goes via stdin so it never appears on the command line or in the process list.

$bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($Password)

try {
    $plainPassword = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr)
    $plainPassword | docker login $registry -u $Username --password-stdin
}
finally {
    $plainPassword = $null
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
}

if ($LASTEXITCODE -ne 0) {
    throw "Registry login failed."
}

try {
    foreach ($t in $tags) {
        Write-Host "Pushing $repository`:$t..." -ForegroundColor Green

        docker push "$repository`:$t"

        if ($LASTEXITCODE -ne 0) {
            throw "Docker push failed for $repository`:$t."
        }
    }
}
finally {
    docker logout $registry | Out-Null
}

Write-Host "Push successful!" -ForegroundColor Green
foreach ($t in $tags) { Write-Host "  $repository`:$t" }
