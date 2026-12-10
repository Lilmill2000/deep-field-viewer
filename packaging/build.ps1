<#
Builds the downloadable release into build\release:
  DeepFieldViewer-<version>-Setup.exe     one-click installer (no admin needed)
  DeepFieldViewer-<version>-Portable.zip  extract anywhere and run, nothing installed

Needs: the repo's .venv with requirements.txt + pyinstaller installed, and
Inno Setup 6 (winget install JRSoftware.InnoSetup).

    powershell -ExecutionPolicy Bypass -File packaging\build.ps1
#>
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$Py = Join-Path $Root '.venv\Scripts\python.exe'
$Version = (& $Py -c "import ast,sys; t=open(sys.argv[1],encoding='utf-8').read(); print(next(n.value.value for n in ast.parse(t).body if isinstance(n, ast.Assign) and getattr(n.targets[0],'id','')=='__version__'))" (Join-Path $Root 'deep_field_viewer.py')).Trim()
Write-Host "Building Deep Field Viewer $Version"

$parts = $Version.Split('.') + @('0')
$tuple = ($parts[0..3] -join ', ')
(Get-Content (Join-Path $PSScriptRoot 'version_info.txt') -Raw) `
    -replace 'filevers=\([^)]*\)', "filevers=($tuple)" -replace 'prodvers=\([^)]*\)', "prodvers=($tuple)" `
    -replace "'(FileVersion|ProductVersion)', '[^']*'", "'`$1', '$Version'" |
    Set-Content (Join-Path $PSScriptRoot 'version_info.txt') -Encoding utf8

$dist = Join-Path $Root 'build\dist'
$release = Join-Path $Root 'build\release'
Push-Location $PSScriptRoot
try {
    & (Join-Path $Root '.venv\Scripts\pyinstaller.exe') --noconfirm --clean --log-level WARN `
        --distpath $dist --workpath (Join-Path $Root 'build\work') deep_field_viewer.spec
    if ($LASTEXITCODE -ne 0) { throw 'PyInstaller failed' }

    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
              "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 not found (winget install JRSoftware.InnoSetup)' }
    & $iscc /Q "/DAppVersion=$Version" installer.iss
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
} finally { Pop-Location }

$zip = Join-Path $release "DeepFieldViewer-$Version-Portable.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
& $Py -c "import shutil,sys; shutil.make_archive(sys.argv[1][:-4], 'zip', sys.argv[2], 'Deep Field Viewer')" $zip $dist
Get-ChildItem $release | Select-Object Name, @{n='MB'; e={[math]::Round($_.Length / 1MB, 1)}} | Format-Table -AutoSize
