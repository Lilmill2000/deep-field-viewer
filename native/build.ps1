<#
Builds dfv_core.dll (next to imaging.py) from the Rust code in native\src.
The app works without the DLL, only slower, so this is optional when running
from source. Needs Rust (https://rustup.rs). No C compiler is needed: when
Visual Studio's C++ tools aren't installed, Rust's own GNU toolchain is used,
which brings its own linker.

    powershell -ExecutionPolicy Bypass -File native\build.ps1 [-Optional] [-Test]

  -Optional   exit quietly (code 0) when Rust isn't installed
  -Test       also run the crate's tests
#>
param([switch]$Optional, [switch]$Test)
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    $msg = 'Rust is not installed: skipping dfv_core.dll (the app falls back to slower built-in routines).'
    if ($Optional) { Write-Host $msg; exit 0 }
    throw "$msg Install it from https://rustup.rs and run this again."
}

# The default (MSVC) toolchain can only link when Visual Studio's C++ tools are there.
$toolchain = @()
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$msvc = if (Test-Path $vswhere) {
    & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
if (-not $msvc) {
    $gnu = 'stable-x86_64-pc-windows-gnu'
    if (-not ((& rustup toolchain list) -match [regex]::Escape($gnu))) {
        Write-Host "Installing Rust's GNU toolchain (it has its own linker)..."
        & rustup toolchain install $gnu --profile minimal
        if ($LASTEXITCODE -ne 0) { throw 'Could not install the Rust GNU toolchain' }
    }
    $toolchain = @("+$gnu")
}

Push-Location $PSScriptRoot
try {
    if ($Test) {
        & cargo @toolchain test --release --locked
        if ($LASTEXITCODE -ne 0) { throw 'The native tests failed' }
    }
    & cargo @toolchain build --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'Building dfv_core.dll failed' }
} finally { Pop-Location }

$dll = Join-Path $Root 'dfv_core.dll'
$built = Join-Path $PSScriptRoot 'target\release\dfv_core.dll'
# Copies set aside by earlier runs (see below) are removed once nothing uses them.
Get-ChildItem $Root -Filter 'replaced-dfv_core-*.dll' -ErrorAction SilentlyContinue |
    Remove-Item -Force -ErrorAction SilentlyContinue
try {
    Copy-Item $built $dll -Force
} catch {
    # Windows won't overwrite a DLL that a running program has loaded, but it
    # lets the file be renamed: set the old one aside and put the new one in place.
    Rename-Item $dll ('replaced-dfv_core-{0}.dll' -f [DateTime]::Now.Ticks)
    Copy-Item $built $dll -Force
    Write-Host 'dfv_core.dll was in use. Programs that are running keep the old one until they are restarted.'
}
Write-Host "Built $dll ($([math]::Round((Get-Item $dll).Length / 1KB)) KB)"
