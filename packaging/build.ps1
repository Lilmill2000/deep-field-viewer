<#
Builds the downloadable release into build\release:
  DeepFieldViewer-<version>-Setup.exe     one-click installer (no admin needed)
  DeepFieldViewer-<version>-Portable.zip  extract anywhere and run, nothing installed

Releases are normally built (and signed) by GitHub Actions, see
.github\workflows\build.yml. To build locally you need the repo's .venv with
requirements.txt + pyinstaller, and Inno Setup 6 (winget install JRSoftware.InnoSetup).

    powershell -ExecutionPolicy Bypass -File packaging\build.ps1 [-Stage all|app|package] [-Python <python.exe>] [-SelfTest]

  -Stage app      only the standalone app folder (build\dist\Deep Field Viewer)
  -Stage package  only the installer and zip, from an existing app folder
                  (the GitHub workflow signs the app's exe in between)
  -SelfTest       after the app stage, run the built exe's --self-test on a test
                  TIFF and a Rice-packed FITS, and check that dfv_core.dll and the
                  codecs did their part (packaging\check_self_test.py)

dfv_core.dll must be built first (native\build.ps1); the app stage stops without it.
#>
param(
    [ValidateSet('all', 'app', 'package')] [string]$Stage = 'all',
    [string]$Python,
    [switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
if (-not $Python) { $Python = Join-Path $Root '.venv\Scripts\python.exe' }
$Version = (& $Python -c "import ast,sys; t=open(sys.argv[1],encoding='utf-8').read(); print(next(n.value.value for n in ast.parse(t).body if isinstance(n, ast.Assign) and getattr(n.targets[0],'id','')=='__version__'))" (Join-Path $Root 'deep_field_viewer.py')).Trim()
Write-Host "Deep Field Viewer $Version, stage: $Stage"

$dist = Join-Path $Root 'build\dist'
$release = Join-Path $Root 'build\release'

if ($Stage -in 'all', 'app') {
    # Stamp the version into the exe's version resource.
    $parts = $Version.Split('.') + @('0', '0', '0')
    $tuple = ($parts[0..3] -join ', ')
    $vi = Join-Path $PSScriptRoot 'version_info.txt'
    (Get-Content $vi -Raw) `
        -replace 'filevers=\([^)]*\)', "filevers=($tuple)" -replace 'prodvers=\([^)]*\)', "prodvers=($tuple)" `
        -replace "'(FileVersion|ProductVersion)', '[^']*'", "'`$1', '$Version'" |
        Set-Content $vi -Encoding utf8 -NoNewline

    Push-Location $PSScriptRoot
    try {
        & $Python -m PyInstaller --noconfirm --clean --log-level WARN `
            --distpath $dist --workpath (Join-Path $Root 'build\work') deep_field_viewer.spec
        if ($LASTEXITCODE -ne 0) { throw 'PyInstaller failed' }
    } finally { Pop-Location }

    if ($SelfTest) {
        $exe = Join-Path $dist 'Deep Field Viewer\Deep Field Viewer.exe'
        $tests = Join-Path $Root 'build\selftest'
        New-Item -ItemType Directory -Force $tests | Out-Null
        foreach ($t in @(@{ file = 'test.tif'; size = @('4000', '3000'); how = 'deflate TIFF' },
                         @{ file = 'rice.fits'; size = @(); how = '16-bit FITS, unpacked' })) {
            $image = Join-Path $tests $t.file
            & $Python (Join-Path $PSScriptRoot 'make_test_image.py') $image @($t.size)
            if ($LASTEXITCODE -ne 0) { throw "Could not write $($t.file)" }
            & $Python (Join-Path $PSScriptRoot 'check_self_test.py') $exe $image (Join-Path $tests ($t.file + '-out')) --load-how $t.how
            if ($LASTEXITCODE -ne 0) { throw "The built app failed its self-test on $($t.file)" }
        }
    }
}

if ($Stage -in 'all', 'package') {
    if (-not (Test-Path (Join-Path $dist 'Deep Field Viewer\Deep Field Viewer.exe'))) {
        throw "No app folder in ${dist}: run the 'app' stage first"
    }
    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
              "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 not found (winget install JRSoftware.InnoSetup)' }
    # A backslash sequence turned into a control character by some tool once broke the
    # installer's #include line; refuse to build with one.
    $iss = Join-Path $PSScriptRoot 'installer.iss'
    $bad = @([IO.File]::ReadAllBytes($iss) | Where-Object { $_ -lt 32 -and $_ -notin 9, 10, 13 })
    if ($bad.Count) { throw "installer.iss holds $($bad.Count) control character(s)" }
    # The installer offers the app under "Open with" for every type it reads.
    & $Python (Join-Path $PSScriptRoot 'filetypes.py') (Join-Path $Root 'build\filetypes.iss')
    if ($LASTEXITCODE -ne 0) { throw 'Could not list the file types' }
    Push-Location $PSScriptRoot
    try {
        & $iscc /Q "/DAppVersion=$Version" installer.iss
        if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
    } finally { Pop-Location }

    $zip = Join-Path $release "DeepFieldViewer-$Version-Portable.zip"
    Remove-Item $zip -ErrorAction SilentlyContinue
    & $Python -c "import shutil,sys; shutil.make_archive(sys.argv[1][:-4], 'zip', sys.argv[2], 'Deep Field Viewer')" $zip $dist
    Get-ChildItem $release | Select-Object Name, @{n='MB'; e={[math]::Round($_.Length / 1MB, 1)}} | Format-Table -AutoSize
}
