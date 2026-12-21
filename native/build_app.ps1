<#
Builds dfv_app.exe, the native command line of Deep Field Viewer (Phase 2 of
docs/SPEED_PLAN.md; docs/PHASE2_DESIGN.md section 2.4). The exe stays in
native\target\release: this script copies nothing anywhere. dfv_core.dll is
still built by build.ps1, which this does not touch.

    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 [-Test]
    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 -Env

  -Test       also run the engine's and the app's tests
  -Env        only print the build environment below (as PowerShell and as
              Git Bash lines), so that a direct `cargo` call can set the same
              variables; nothing is built

The toolchain is chosen as build.ps1 chooses it: the default (MSVC) one when
Visual Studio's C++ tools are there, else Rust's GNU toolchain. The `windows`
crate declares its imports through raw-dylib, so with the GNU toolchain rustc
runs dlltool (GNU binutils) while building: %USERPROFILE%\dev-tools\binutils
is put first on PATH for the build only.

The engine compiles C (PHASE5_DESIGN 0.2 and 3.3; from P5-7, libjpeg-turbo
through turbojpeg-sys), so the build also gets, for the build only:
  - dev-tools\cmake\bin (CMake 4.5.1) and dev-tools\nasm-3.02 (NASM 3.02),
    then dev-tools\mingw64\bin (WinLibs GCC, msvcrt build; mingw32-make) on
    PATH, in that order: WinLibs also bundles a CMake (4.4.4) and a NASM
    (3.01), and the standalone ones of SPEED_PLAN 4 come first;
  - ASM_NASM naming NASM 3.02 (CMake looks for an assembler beside the C
    compiler first, and would take WinLibs' NASM 3.01);
  - CMAKE_GENERATOR=MinGW Makefiles (CMake ignores a CMAKE_MAKE_PROGRAM
    variable);
  - with the GNU toolchain, CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER set to
    Rust's own linker (the gcc in the toolchain's self-contained folder).
    WinLibs has an x86_64-w64-mingw32-gcc.exe too, and rustc takes the first
    one on PATH that is not its own: the C is compiled by WinLibs' gcc and
    still linked by Rust's (3.3; WinLibs' gcc becomes the linker only with
    the first C++ library, P5-4).
Never -march=native: libjpeg-turbo picks its SIMD code at run time.
#>
param([switch]$Test, [switch]$Env)
$ErrorActionPreference = 'Stop'

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    throw 'Rust is not installed. Install it from https://rustup.rs and run this again.'
}

# The default (MSVC) toolchain can only link when Visual Studio's C++ tools are there.
$toolchain = @()
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$msvc = if (Test-Path $vswhere) {
    & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
$gnu = 'stable-x86_64-pc-windows-gnu'
if (-not $msvc) {
    if (-not ((& rustup toolchain list) -match [regex]::Escape($gnu))) {
        Write-Host "Installing Rust's GNU toolchain (it has its own linker)..."
        & rustup toolchain install $gnu --profile minimal
        if ($LASTEXITCODE -ne 0) { throw 'Could not install the Rust GNU toolchain' }
    }
    $toolchain = @("+$gnu")
}

# The build environment (see above).
$tools = "$env:USERPROFILE\dev-tools"
$binutils = "$tools\binutils"
$cPath = @("$tools\cmake\bin", "$tools\nasm-3.02", "$tools\mingw64\bin")
foreach ($dir in $cPath) {
    if (-not (Test-Path $dir)) { throw "The C build tools are missing: $dir (PHASE5_DESIGN 0.2)" }
}
$vars = [ordered]@{ 'CMAKE_GENERATOR' = 'MinGW Makefiles'; 'ASM_NASM' = "$tools\nasm-3.02\nasm.exe" }
if (-not $msvc) {
    $sysroot = (& rustup run $gnu rustc --print sysroot).Trim()
    $linker = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained\x86_64-w64-mingw32-gcc.exe'
    if (-not (Test-Path $linker)) { throw "Rust's own linker is missing: $linker" }
    $vars['CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER'] = $linker
}
$front = @($binutils) + $cPath

if ($Env) {
    Write-Host '# PowerShell:'
    Write-Host ('$env:PATH = "{0};$env:PATH"' -f ($front -join ';'))
    foreach ($k in $vars.Keys) { Write-Host ('$env:{0} = "{1}"' -f $k, $vars[$k]) }
    Write-Host '# Git Bash:'
    $bash = $front | ForEach-Object { '/' + ($_ -replace '^([A-Za-z]):', '$1').ToLower().Substring(0, 1) + ($_ -replace '^[A-Za-z]:', '' -replace '\\', '/') }
    Write-Host ('export PATH="{0}:$PATH"' -f ($bash -join ':'))
    foreach ($k in $vars.Keys) { Write-Host ('export {0}="{1}"' -f $k, $vars[$k]) }
    exit 0
}

$oldPath = $env:PATH
$oldVars = @{}
foreach ($k in $vars.Keys) { $oldVars[$k] = [Environment]::GetEnvironmentVariable($k, 'Process') }
Push-Location $PSScriptRoot
try {
    $env:PATH = (($front -join ';') + ";$oldPath")
    foreach ($k in $vars.Keys) { [Environment]::SetEnvironmentVariable($k, $vars[$k], 'Process') }
    if ($Test) {
        & cargo @toolchain test -p dfv_engine -p dfv_app --release --locked
        if ($LASTEXITCODE -ne 0) { throw 'The engine or app tests failed' }
    }
    & cargo @toolchain build -p dfv_app --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'Building dfv_app.exe failed' }
} finally {
    $env:PATH = $oldPath
    foreach ($k in $vars.Keys) { [Environment]::SetEnvironmentVariable($k, $oldVars[$k], 'Process') }
    Pop-Location
}

$exe = Join-Path $PSScriptRoot 'target\release\dfv_app.exe'
Write-Host "Built $exe ($([math]::Round((Get-Item $exe).Length / 1KB)) KB)"
