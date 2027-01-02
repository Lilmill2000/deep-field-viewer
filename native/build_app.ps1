<#
Builds dfv_app.exe, the native command line of Deep Field Viewer (Phase 2 of
docs/SPEED_PLAN.md; docs/PHASE2_DESIGN.md section 2.4), and dfv_console.exe,
its console helper (docs/PHASE6_DESIGN.md 7.4). Both stay in
native\target\release: this script copies nothing anywhere. dfv_core.dll is
still built by build.ps1, which this does not touch.

    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 [-Test]
    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 -Deps
    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 -Env
    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 -Check
    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 -Package
    powershell -ExecutionPolicy Bypass -File native\build_app.ps1 -Arm [-Deps | -Env | -Package]

  -Test       also run the engine's and the app's tests
  -Deps       build the C and C++ libraries the engine links (dav1d, libjxl,
              libwebp, libaom, OpenJPEG, liblzma) and nothing else: once
              after a checkout, and again when third_party changes. Offline,
              from the archives in third_party\src, each checked against its
              SHA-256 in third_party\sources.toml; a library already built
              from the same source, options and tools is skipped (about 4
              minutes for all on this PC). See third_party\build_deps.py.
              Needs Python 3.11 or later (the repository's .venv, else the
              one on PATH) and Git for Windows, whose perl libaom's build uses
  -Env        only print the build environment below (as PowerShell and as
              Git Bash lines), so that a direct `cargo` call can set the same
              variables; nothing is built
  -Check      only look whether the core, the engine and the program, with their tests,
              compile for Linux, macOS and Windows on Arm (`cargo check` with
              DFV_CHECK_ONLY=1: no C library is needed or linked; about half a
              minute each), and say what is left. Needs the targets of
              Rust's GNU toolchain: rustup target add --toolchain
              stable-x86_64-pc-windows-gnu <target>; one that is not there is
              skipped
  -Package    the two programs and the Explorer's DLL (dfv_thumbs.dll) that are
              shipped (packaging\build.ps1), into
              native\target\package: no path of the PC that builds them is in
              them, and Rust is the version whose licences the package names
  -Arm        the same for Windows on Arm (aarch64-pc-windows-gnullvm), whose
              files have folders of their own: native\target\package\
              aarch64-pc-windows-gnullvm\release and so on. Needs llvm-mingw in
              dev-tools\llvm-mingw, or in the folder DFV_LLVM_MINGW names
              (native\ci\windows-tools\llvm-mingw.sh has which, its address
              and its hash), and rustup target add --toolchain
              stable-x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm. Its tests
              run only there (native.yml)

The build tools are looked for in the folder DFV_TOOLS names, else in
dev-tools in the user's own folder.

Always Rust's GNU toolchain: the C and C++ libraries are built by GCC (WinLibs
16.2), whose C++ objects Microsoft's linker cannot take. The `windows` crate
declares its imports through raw-dylib, so rustc runs dlltool (GNU binutils)
while building: dev-tools\binutils is put first on PATH for the build only.

The engine compiles C itself too (PHASE5_DESIGN 0.2 and 3.3; libjpeg-turbo
through turbojpeg-sys), so the build also gets, for the build only:
  - dev-tools\cmake\bin (CMake 4.5.1) and dev-tools\nasm-3.02 (NASM 3.02),
    then dev-tools\mingw64\bin (WinLibs GCC, msvcrt build; mingw32-make) on
    PATH, in that order: WinLibs also bundles a CMake (4.4.4) and a NASM
    (3.01), and the standalone ones of SPEED_PLAN 4 come first;
  - ASM_NASM naming NASM 3.02 (CMake looks for an assembler beside the C
    compiler first, and would take WinLibs' NASM 3.01);
  - CMAKE_GENERATOR=MinGW Makefiles (CMake ignores a CMAKE_MAKE_PROGRAM
    variable);
  - CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER set to WinLibs' gcc.exe
    (P5-3a): libjxl is C++, and its objects, libstdc++, libgcc_eh and
    winpthreads must all come from the one GCC. Seeing a linker outside its
    own folders, rustc also takes the C runtime's start-up objects from it.
    build.ps1 (dfv_core.dll) keeps Rust's own linker.
For Windows on Arm (P6-N3f, PHASE6_DESIGN 7.5) the C and C++ compiler and the
linker are llvm-mingw's clang and lld: GCC and Microsoft's linker can't, for the
same reasons as above. rustc writes the import libraries itself there, and the C
runtime is Windows' own (ucrtbase.dll).
Never -march=native: every library picks its SIMD code at run time.
#>
param([switch]$Test, [switch]$Deps, [switch]$Env, [switch]$Check, [switch]$Package, [switch]$Arm)
$ErrorActionPreference = 'Stop'

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    throw 'Rust is not installed. Install it from https://rustup.rs and run this again.'
}

$gnu = 'stable-x86_64-pc-windows-gnu'
if (-not ((& rustup toolchain list) -match [regex]::Escape($gnu))) {
    Write-Host "Installing Rust's GNU toolchain..."
    & rustup toolchain install $gnu --profile minimal
    if ($LASTEXITCODE -ne 0) { throw 'Could not install the Rust GNU toolchain' }
}
$armTarget = 'aarch64-pc-windows-gnullvm'
if ($Arm -and ($Test -or $Check)) { throw '-Arm goes with -Deps, -Env and -Package: the tests run on Windows on Arm alone, and -Check looks at that target anyway' }
if ($Package) {
    $list = if ($Arm) { 'windows-arm64.txt' } else { 'windows.txt' }
    $notices = Join-Path $PSScriptRoot "third_party\notices\$list"
    $rust = (Select-String -Path $notices -Pattern "^  Rust's standard library +(\S+)").Matches[0].Groups[1].Value
    if ((& rustc "+$gnu" -V) -notlike "rustc $rust *") {
        $gnu = "$rust-x86_64-pc-windows-gnu"
        if (-not ((& rustup toolchain list) -match "^$([regex]::Escape($gnu))")) {
            throw "third_party\notices\$list holds the licences of Rust ${rust}: make it again (third_party\notices.py), or rustup toolchain install $gnu --profile minimal"
        }
    }
}
$toolchain = @("+$gnu")

# The build environment (see above).
$tools = $env:DFV_TOOLS
if (-not $tools) { $tools = "$env:USERPROFILE\dev-tools" }
$binutils = "$tools\binutils"
$cPath = @("$tools\cmake\bin", "$tools\nasm-3.02", "$tools\mingw64\bin")
foreach ($dir in $cPath) {
    if (-not (Test-Path $dir)) { throw "The C build tools are missing: $dir (PHASE5_DESIGN 0.2)" }
}
$vars = [ordered]@{
    'CMAKE_GENERATOR' = 'MinGW Makefiles'
    'ASM_NASM' = "$tools\nasm-3.02\nasm.exe"
    'CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER' = "$tools\mingw64\bin\gcc.exe"
}
if ($Arm) {
    # (Last on PATH: it has tools of the same names as WinLibs, which builds what runs here.)
    $llvm = if ($env:DFV_LLVM_MINGW) { "$env:DFV_LLVM_MINGW\bin" } else { "$tools\llvm-mingw\bin" }
    if (-not (Test-Path "$llvm\aarch64-w64-mingw32-clang.exe")) { throw "llvm-mingw is missing: $llvm (native\ci\windows-tools\llvm-mingw.sh)" }
    $cPath += $llvm
    $vars['CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER'] = "$llvm\aarch64-w64-mingw32-clang.exe"
    $vars['CC_aarch64_pc_windows_gnullvm'] = "$llvm\aarch64-w64-mingw32-clang.exe"
    $vars['CXX_aarch64_pc_windows_gnullvm'] = "$llvm\aarch64-w64-mingw32-clang++.exe"
    $vars['AR_aarch64_pc_windows_gnullvm'] = "$llvm\llvm-ar.exe"
    # (For libjpeg-turbo, whose CMake would take WinLibs' gcc.)
    $vars['DFV_LLVM_MINGW'] = Split-Path -Parent $llvm
    $vars['CMAKE_TOOLCHAIN_FILE_aarch64_pc_windows_gnullvm'] = "$PSScriptRoot\ci\windows-tools\windows-arm64.cmake" -replace '\\', '/'
}
if ($Check) {
    # turbojpeg-sys would build libjpeg-turbo for the other system: it is told there is one.
    $vars['DFV_CHECK_ONLY'] = '1'
    $vars['TURBOJPEG_SOURCE'] = 'explicit'
    $vars['TURBOJPEG_LIB_DIR'] = $PSScriptRoot
}
$folder = if ($Arm) { "$armTarget\release" } else { 'release' }
$out = "target\$folder"
$goal = @()
if ($Arm) { $goal += @('--target', $armTarget) }
if ($Package) {
    # Panics name their source files: by these names, not by where they lie here.
    # (Of two that fit, the later one counts.)
    $out = "target\package\$folder"
    $goal += @('--target-dir', 'target\package')
    $cargoHome = $env:CARGO_HOME
    if (-not $cargoHome) { $cargoHome = "$env:USERPROFILE\.cargo" }
    $vars['CARGO_ENCODED_RUSTFLAGS'] = @("$env:USERPROFILE=home", "$cargoHome\registry\src=crates", "$(Split-Path -Parent $PSScriptRoot)=dfv" |
        ForEach-Object { "--remap-path-prefix=$_" }) -join [char]0x1f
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

if ($Deps) {
    $python = Join-Path (Split-Path -Parent $PSScriptRoot) '.venv\Scripts\python.exe'
    if (-not (Test-Path $python)) {
        $found = Get-Command python -ErrorAction SilentlyContinue
        if (-not $found) { throw 'Python 3.11 or later is needed to build the libraries: no .venv and no python on PATH' }
        $python = $found.Source
    }
    $git = Get-Command git -ErrorAction SilentlyContinue
    $perl = @("$env:ProgramFiles\Git\usr\bin\perl.exe")
    if ($git) { $perl += Join-Path (Split-Path -Parent (Split-Path -Parent $git.Source)) 'usr\bin\perl.exe' }
    $perl = $perl | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $perl) { throw 'perl is missing: libaom''s build uses the one in Git for Windows (Git\usr\bin\perl.exe)' }
    & $python -I (Join-Path $PSScriptRoot 'third_party\build_deps.py') --tools $tools --perl $perl @(if ($Arm) { '--target', $armTarget })
    if ($LASTEXITCODE -ne 0) { throw 'Building the C and C++ libraries failed (see above)' }
    exit 0
}

$oldPath = $env:PATH
$oldVars = @{}
foreach ($k in $vars.Keys) { $oldVars[$k] = [Environment]::GetEnvironmentVariable($k, 'Process') }
Push-Location $PSScriptRoot
try {
    $env:PATH = (($front -join ';') + ";$oldPath")
    foreach ($k in $vars.Keys) { [Environment]::SetEnvironmentVariable($k, $vars[$k], 'Process') }
    if ($Check) {
        $there = & rustup target list --installed --toolchain $gnu
        $failed = @()
        $passed = @()
        foreach ($target in 'x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu', 'x86_64-apple-darwin', 'aarch64-apple-darwin', $armTarget) {
            if ($there -notcontains $target) { Write-Host "${target}: skipped, Rust's part for it is not installed"; continue }
            foreach ($crate in 'dfv_core', 'dfv_engine', 'dfv_jobs', 'dfv_app', 'dfv_server', 'dfv_lib', 'dfv_thumbs') {
                & cargo @toolchain check -p $crate --all-targets --release --locked --keep-going --message-format short --target $target
                if ($LASTEXITCODE -eq 0) { $passed += "$crate for $target" } else { $failed += "$crate for $target" }
            }
        }
        if ($passed) { Write-Host "Compile, program and tests: $($passed -join ', ')" }
        if ($failed) { throw "Left (see above): $($failed -join ', ')" }
        if (-not $passed) { throw 'None of the targets is installed: nothing was looked at' }
        return
    }
    if ($Test) {
        & cargo @toolchain test -p dfv_engine -p dfv_jobs -p dfv_app -p dfv_thumbs --release --locked
        if ($LASTEXITCODE -ne 0) { throw 'The engine or app tests failed' }
    }
    & cargo @toolchain build -p dfv_app --release --locked @goal
    if ($LASTEXITCODE -ne 0) { throw 'Building dfv_app.exe and dfv_console.exe failed' }
    if ($Package) {
        # (On its own: with the other two in one build its crates' features would count for them, too.)
        & cargo @toolchain build -p dfv_thumbs --release --locked @goal
        if ($LASTEXITCODE -ne 0) { throw 'Building dfv_thumbs.dll failed' }
    }
} finally {
    $env:PATH = $oldPath
    foreach ($k in $vars.Keys) { [Environment]::SetEnvironmentVariable($k, $oldVars[$k], 'Process') }
    Pop-Location
}

foreach ($name in @('dfv_app.exe', 'dfv_console.exe') + @(if ($Package) { 'dfv_thumbs.dll' })) {
    $exe = Join-Path $PSScriptRoot "$out\$name"
    $size = (Get-Item $exe).Length
    Write-Host "Built $exe ($([math]::Round($size / 1KB)) KB)"
    # (It starts before every command. 250 KB, and its version. For Arm no one has measured it yet.)
    $most = if ($Arm) { 400KB } else { 300KB }
    if ($name -eq 'dfv_console.exe' -and $size -gt $most) { throw "$name has $size bytes: at most $most (docs/PHASE6_DESIGN.md 7.4)" }
}
