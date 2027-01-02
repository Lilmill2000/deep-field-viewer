<#
Builds the Windows downloads into build\release (P6-R2, docs/PHASE6_DESIGN.md 7.4):
  DeepFieldViewer-<version>-Setup.exe           one-click installer (no admin needed). It holds the
                                                programs for x86-64 and for Arm and installs the
                                                PC's own: nobody has to know which one that is;
                                                and the DLL for the Explorer's thumbnails
  DeepFieldViewer-<version>-Portable.zip        extract anywhere and run, nothing installed: x86-64
  DeepFieldViewer-<version>-Portable-arm64.zip  the same for Windows on Arm

    powershell -ExecutionPolicy Bypass -File packaging\build.ps1 [-Stage all|app|package] [-Python <python.exe>] [-X64Only]

  -Stage app      only the app folders (build\dist\Deep Field Viewer, and Arm's in
                  build\dist\arm64): both programs, from one build for each kind of
                  PC (native\build_app.ps1 -Package, with -Arm), and the licences
  -Stage package  only the installer and the zips, from app folders that are there
  -X64Only        without Windows on Arm: for a try on a PC that has no llvm-mingw.
                  Not to be shipped

Whoever signs does it in between: first `Deep Field Viewer.exe` and `.com` in both app
folders and the `dfv_thumbs.dll` beside each, then the installer (.github\workflows\package-windows.yml has the steps).
Nothing here asks for a key. The version is the one in native\dfv_app\Cargo.toml.
packaging\check_package.py looks at what was made and refuses what shouldn't be shipped.

Needs what native\build_app.ps1 needs, its libraries (-Deps, and -Deps -Arm), Python 3.11 or later and
Inno Setup 6. Nothing is installed or registered, and no installer is run.
#>
param(
    [ValidateSet('all', 'app', 'package')] [string]$Stage = 'all',
    [string]$Python,
    [switch]$X64Only
)
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
if (-not $Python) { $Python = Join-Path $Root '.venv\Scripts\python.exe' }
if (-not (Test-Path $Python)) { $Python = (Get-Command python).Source }
$Version = & $Python -c "import sys; sys.path.insert(0, sys.argv[1]); import filetypes; print(filetypes.version())" $PSScriptRoot
if ($LASTEXITCODE -ne 0) { throw 'No version in native\dfv_app\Cargo.toml' }
Write-Host "Deep Field Viewer $Version, stage: $Stage"

$dist = Join-Path $Root 'build\dist\Deep Field Viewer'
$kinds = @(@{ Name = 'x64'; Dist = $dist; Built = 'release'; Notices = 'windows.txt'; Zip = 'Portable' })
if (-not $X64Only) {
    $kinds += @{ Name = 'arm64'; Dist = Join-Path $Root 'build\dist\arm64\Deep Field Viewer'
                 Built = 'aarch64-pc-windows-gnullvm\release'; Notices = 'windows-arm64.txt'; Zip = 'Portable-arm64' }
}
$release = Join-Path $Root 'build\release'

if ($Stage -in 'all', 'app') {
    foreach ($kind in $kinds) {
        & (Join-Path $Root 'native\build_app.ps1') -Package -Arm:($kind.Name -eq 'arm64')
        $built = Join-Path $Root "native\target\package\$($kind.Built)"
        if (Test-Path $kind.Dist) { Remove-Item $kind.Dist -Recurse -Force }
        New-Item -ItemType Directory -Force $kind.Dist | Out-Null
        Copy-Item (Join-Path $built 'dfv_app.exe') (Join-Path $kind.Dist 'Deep Field Viewer.exe')
        Copy-Item (Join-Path $built 'dfv_console.exe') (Join-Path $kind.Dist 'Deep Field Viewer.com')
        Copy-Item (Join-Path $Root 'LICENSE') (Join-Path $kind.Dist 'LICENSE.txt')
        Copy-Item (Join-Path $Root "native\third_party\notices\$($kind.Notices)") (Join-Path $kind.Dist 'licences.txt')
        # (Beside the app folder, not in it: the installer alone has it, as it has to be registered.)
        Copy-Item (Join-Path $built 'dfv_thumbs.dll') (Join-Path (Split-Path -Parent $kind.Dist) 'dfv_thumbs.dll')
        & $Python (Join-Path $PSScriptRoot 'check_package.py') app $kind.Name
        if ($LASTEXITCODE -ne 0) { throw "The app folder for $($kind.Name) is not as it must be" }
    }
    # (Of the one that runs here. The other is made from the same source, and is asked on a PC with Arm by windows\test_setup.py.)
    & $Python (Join-Path $PSScriptRoot 'filetypes.py') --check --app (Join-Path $dist 'Deep Field Viewer.exe')
    if ($LASTEXITCODE -ne 0) { throw 'The file types are not those of this program' }
}

if ($Stage -in 'all', 'package') {
    foreach ($kind in $kinds) {
        if (-not (Test-Path (Join-Path $kind.Dist 'Deep Field Viewer.exe'))) { throw "No app folder in $($kind.Dist): run the 'app' stage first" }
    }
    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
              "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 not found (winget install JRSoftware.InnoSetup)' }
    if (Test-Path $release) { Remove-Item $release -Recurse -Force }
    New-Item -ItemType Directory -Force $release | Out-Null
    & $iscc /Q "/DAppVersion=$Version" @(if ($X64Only) { '/DX64Only' }) (Join-Path $PSScriptRoot 'installer.iss')
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
    foreach ($kind in $kinds) {
        & $Python -c "import shutil, sys; shutil.make_archive(sys.argv[1], 'zip', sys.argv[2], 'Deep Field Viewer')" `
            (Join-Path $release "DeepFieldViewer-$Version-$($kind.Zip)") (Split-Path -Parent $kind.Dist)
        if ($LASTEXITCODE -ne 0) { throw 'Making the zip failed' }
    }
    & $Python (Join-Path $PSScriptRoot 'check_package.py') release --iscc $iscc @(if ($X64Only) { '--x64-only' })
    if ($LASTEXITCODE -ne 0) { throw 'The downloads are not as they must be' }
}
