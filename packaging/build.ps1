<#
Builds the Windows downloads into build\release (P6-R2, docs/PHASE6_DESIGN.md 7.4):
  DeepFieldViewer-<version>-Setup.exe     one-click installer (no admin needed)
  DeepFieldViewer-<version>-Portable.zip  extract anywhere and run, nothing installed

    powershell -ExecutionPolicy Bypass -File packaging\build.ps1 [-Stage all|app|package] [-Python <python.exe>]

  -Stage app      only the app folder (build\dist\Deep Field Viewer): both programs,
                  from one build (native\build_app.ps1 -Package), and the licences
  -Stage package  only the installer and the zip, from an app folder that is there

Whoever signs does it in between: first `Deep Field Viewer.exe` and `.com` in the app
folder, then the installer (.github\workflows\package-windows.yml has the steps).
Nothing here asks for a key. The version is the one in native\dfv_app\Cargo.toml.
packaging\check_package.py looks at what was made and refuses what shouldn't be shipped.

Needs what native\build_app.ps1 needs, its libraries (-Deps), Python 3.11 or later and
Inno Setup 6. Nothing is installed or registered, and no installer is run.
#>
param(
    [ValidateSet('all', 'app', 'package')] [string]$Stage = 'all',
    [string]$Python
)
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
if (-not $Python) { $Python = Join-Path $Root '.venv\Scripts\python.exe' }
if (-not (Test-Path $Python)) { $Python = (Get-Command python).Source }
$Version = & $Python -c "import sys; sys.path.insert(0, sys.argv[1]); import filetypes; print(filetypes.version())" $PSScriptRoot
if ($LASTEXITCODE -ne 0) { throw 'No version in native\dfv_app\Cargo.toml' }
Write-Host "Deep Field Viewer $Version, stage: $Stage"

$dist = Join-Path $Root 'build\dist\Deep Field Viewer'
$release = Join-Path $Root 'build\release'

if ($Stage -in 'all', 'app') {
    & (Join-Path $Root 'native\build_app.ps1') -Package
    $built = Join-Path $Root 'native\target\package\release'
    if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
    New-Item -ItemType Directory -Force $dist | Out-Null
    Copy-Item (Join-Path $built 'dfv_app.exe') (Join-Path $dist 'Deep Field Viewer.exe')
    Copy-Item (Join-Path $built 'dfv_console.exe') (Join-Path $dist 'Deep Field Viewer.com')
    Copy-Item (Join-Path $Root 'LICENSE') (Join-Path $dist 'LICENSE.txt')
    Copy-Item (Join-Path $Root 'native\third_party\notices\windows.txt') (Join-Path $dist 'licences.txt')
    & $Python (Join-Path $PSScriptRoot 'filetypes.py') --check --app (Join-Path $dist 'Deep Field Viewer.exe')
    if ($LASTEXITCODE -ne 0) { throw 'The file types are not those of this program' }
    & $Python (Join-Path $PSScriptRoot 'check_package.py') app
    if ($LASTEXITCODE -ne 0) { throw 'The app folder is not as it must be' }
}

if ($Stage -in 'all', 'package') {
    if (-not (Test-Path (Join-Path $dist 'Deep Field Viewer.exe'))) { throw "No app folder in ${dist}: run the 'app' stage first" }
    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
              "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 not found (winget install JRSoftware.InnoSetup)' }
    if (Test-Path $release) { Remove-Item $release -Recurse -Force }
    New-Item -ItemType Directory -Force $release | Out-Null
    & $iscc /Q "/DAppVersion=$Version" (Join-Path $PSScriptRoot 'installer.iss')
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
    & $Python -c "import shutil, sys; shutil.make_archive(sys.argv[1], 'zip', sys.argv[2], 'Deep Field Viewer')" `
        (Join-Path $release "DeepFieldViewer-$Version-Portable") (Split-Path -Parent $dist)
    if ($LASTEXITCODE -ne 0) { throw 'Making the zip failed' }
    & $Python (Join-Path $PSScriptRoot 'check_package.py') release --iscc $iscc
    if ($LASTEXITCODE -ne 0) { throw 'The downloads are not as they must be' }
}
