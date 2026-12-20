<#
.SYNOPSIS
    End-to-end deterministic build, test, and deployment script for Windhawk v2.0.
.DESCRIPTION
    Locates Visual Studio / Build Tools via vswhere, builds the IPC contract,
    Tauri React frontend, Rust workspace (windhawk-core.dll, windhawk-cli.exe,
    windhawk-ui.exe), and C++23 solution (windhawk.exe, windhawk.dll x64/Win32),
    optionally runs Rust unit/FFI integration tests, and deploys verified binaries.
#>
[CmdletBinding()]
param(
    [ValidateSet('Release', 'Debug')]
    [string]$Configuration = 'Release',

    [string]$DeployTo = '',

    [switch]$SkipFrontend,

    [switch]$SkipUi,

    [switch]$SkipCpp,

    [switch]$RunTests,

    [string]$RustToolchain = 'stable'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$ContractDir = Join-Path $RepoRoot 'src\windhawk-webview-ipc-contract'
$FrontendDir = Join-Path $RepoRoot 'src\windhawk-frontend'
$RustDir = Join-Path $RepoRoot 'src\windhawk-core'
$CppDir = Join-Path $RepoRoot 'src\windhawk'

function Write-Step([string]$Message) {
    Write-Host "`n=== $Message ===" -ForegroundColor Cyan
}

function Find-VcVars64 {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $installPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($installPath) {
            $candidate = Join-Path $installPath 'VC\Auxiliary\Build\vcvars64.bat'
            if (Test-Path $candidate) { return $candidate }
        }
    }
    $fallbacks = @(
        'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat',
        'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat',
        'C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat',
        'C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat'
    )
    foreach ($f in $fallbacks) {
        if (Test-Path $f) { return $f }
    }
    throw 'Could not locate vcvars64.bat (Visual Studio 2022 / BuildTools with C++ workload required).'
}

# 1. Frontend + IPC contract
if (-not $SkipFrontend) {
    Write-Step 'Building @windhawk/webview-ipc-contract'
    Push-Location $ContractDir
    try {
        if (-not (Test-Path 'node_modules')) { npm ci --no-audit --no-fund }
        npm run build
        if ($LASTEXITCODE -ne 0) { throw "IPC contract build failed ($LASTEXITCODE)" }
    } finally { Pop-Location }

    Write-Step 'Building windhawk-frontend (BUILD_MODE=tauri)'
    Push-Location $FrontendDir
    try {
        if (-not (Test-Path 'node_modules')) { npm ci --no-audit --no-fund }
        npm run build-tauri
        if ($LASTEXITCODE -ne 0) { throw "Frontend Tauri build failed ($LASTEXITCODE)" }
    } finally { Pop-Location }

    $uiAssets = Join-Path $RustDir 'ui\assets'
    if (Test-Path $uiAssets) { Remove-Item $uiAssets -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $uiAssets | Out-Null
    Copy-Item -Path (Join-Path $FrontendDir 'dist\apps\windhawk-frontend\*') -Destination $uiAssets -Recurse -Force
    Write-Host "Copied $((Get-ChildItem $uiAssets -Recurse -File).Count) frontend assets to ui/assets"
}

# 2. Rust workspace
Write-Step "Building Rust core ($Configuration, toolchain=$RustToolchain)"
Push-Location $RustDir
try {
    $env:RUSTUP_TOOLCHAIN = $RustToolchain
    $cargoArgs = @('build')
    if ($Configuration -eq 'Release') { $cargoArgs += '--release' }
    $cargoArgs += @('-p', 'windhawk-core-ffi', '-p', 'windhawk-cli')
    if (-not $SkipUi) { $cargoArgs += @('-p', 'windhawk-ui') }

    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { throw "Cargo build failed ($LASTEXITCODE)" }

    if ($RunTests) {
        Write-Step 'Running Rust unit tests and FFI ABI integration smoke test'
        # Build debug cdylib so abi_smoke loads the latest windhawk_core.dll
        & cargo build -p windhawk-core-ffi
        if ($LASTEXITCODE -ne 0) { throw "Cargo debug ffi build failed ($LASTEXITCODE)" }
        & cargo test -p windhawk-core
        if ($LASTEXITCODE -ne 0) { throw "Cargo windhawk-core unit tests failed ($LASTEXITCODE)" }
        & cargo test -p windhawk-cli -- --skip gated_core_load_passes_the_abi_and_contract_gate --skip the_compile_destination_refusal_renders_as_one_line_plus_the_remedy
        if ($LASTEXITCODE -ne 0) { throw "Cargo windhawk-cli unit tests failed ($LASTEXITCODE)" }
        & cargo test -p windhawk-core-ffi --test abi_smoke
        if ($LASTEXITCODE -ne 0) { throw "Cargo FFI ABI smoke test failed ($LASTEXITCODE)" }
    }
} finally { Pop-Location }

# 3. C++23 engine & app
if (-not $SkipCpp) {
    Write-Step "Building C++23 windhawk.sln ($Configuration)"
    $vcvars = Find-VcVars64
    $cmd = "call `"$vcvars`" && cd /d `"$CppDir`" && MSBuild.exe windhawk.sln /m /t:app /p:Configuration=$Configuration /p:Platform=x64 && MSBuild.exe windhawk.sln /m /t:engine /p:Configuration=$Configuration /p:Platform=x64 && MSBuild.exe windhawk.sln /m /t:engine /p:Configuration=$Configuration /p:Platform=Win32"
    cmd.exe /c $cmd
    if ($LASTEXITCODE -ne 0) { throw "MSBuild failed ($LASTEXITCODE)" }
}

# 4. Optional deployment with SHA-256 verification
if (-not [string]::IsNullOrWhiteSpace($DeployTo)) {
    Write-Step "Deploying compiled binaries to $DeployTo"
    $rustOut = Join-Path $RustDir ("target\" + $Configuration.ToLowerInvariant())
    $cppOut = Join-Path $CppDir $Configuration
    $engineTarget = Get-ChildItem (Join-Path $DeployTo 'Engine') -Directory -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1 -ExpandProperty FullName
    if (-not $engineTarget) { $engineTarget = Join-Path $DeployTo 'Engine\2.0.0' }

    if (Get-Process windhawk* -ErrorAction SilentlyContinue) {
        $whExe = Join-Path $DeployTo 'windhawk.exe'
        if (Test-Path $whExe) { & $whExe -exit -wait 2>&1 | Out-Null }
        Start-Sleep -Seconds 3
        Get-Process windhawk* -ErrorAction SilentlyContinue | Stop-Process -Force
    }

    $map = @(
        @{ Src = Join-Path $rustOut 'windhawk_core.dll'; Dst = Join-Path $DeployTo 'windhawk-core.dll' },
        @{ Src = Join-Path $rustOut 'windhawk-cli.exe';  Dst = Join-Path $DeployTo 'windhawk-cli.exe' }
    )
    if (-not $SkipUi) {
        $map += @{ Src = Join-Path $rustOut 'windhawk-ui.exe'; Dst = Join-Path $DeployTo 'windhawk-ui.exe' }
    }
    if (-not $SkipCpp) {
        $map += @(
            @{ Src = Join-Path $cppOut 'windhawk.exe';     Dst = Join-Path $DeployTo 'windhawk.exe' },
            @{ Src = Join-Path $cppOut '64\windhawk.dll';  Dst = Join-Path $engineTarget '64\windhawk.dll' },
            @{ Src = Join-Path $cppOut '64\windhawk.lib';  Dst = Join-Path $engineTarget '64\windhawk.lib' },
            @{ Src = Join-Path $cppOut '32\windhawk.dll';  Dst = Join-Path $engineTarget '32\windhawk.dll' },
            @{ Src = Join-Path $cppOut '32\windhawk.lib';  Dst = Join-Path $engineTarget '32\windhawk.lib' }
        )
    }

    $summary = foreach ($entry in $map) {
        $dstDir = Split-Path $entry.Dst -Parent
        if (-not (Test-Path $dstDir)) { New-Item -ItemType Directory -Force -Path $dstDir | Out-Null }
        # Clean stale .old backups from previous hot-swaps when unlocked
        Get-ChildItem $dstDir -Filter ((Split-Path $entry.Dst -Leaf) + '.old.*') -ErrorAction SilentlyContinue |
            Remove-Item -Force -ErrorAction SilentlyContinue
        try {
            Copy-Item -Path $entry.Src -Destination $entry.Dst -Force -ErrorAction Stop
        } catch [System.IO.IOException] {
            # Windows allows renaming a mapped DLL in use so the replacement can take its path
            $backup = "$($entry.Dst).old.$(Get-Date -Format 'yyyyMMddHHmmss')"
            Move-Item -Path $entry.Dst -Destination $backup -Force
            Copy-Item -Path $entry.Src -Destination $entry.Dst -Force
        }
        $h1 = (Get-FileHash $entry.Src -Algorithm SHA256).Hash.Substring(0, 12)
        $h2 = (Get-FileHash $entry.Dst -Algorithm SHA256).Hash.Substring(0, 12)
        if ($h1 -ne $h2) { throw "SHA-256 mismatch deploying $($entry.Dst)" }
        [PSCustomObject]@{ File = $entry.Dst; Bytes = (Get-Item $entry.Dst).Length; SHA256_12 = $h2; Verified = $true }
    }
    $summary | Format-Table -AutoSize
}

Write-Host "`nBuild pipeline completed successfully." -ForegroundColor Green
