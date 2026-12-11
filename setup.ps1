<#
Deep Field Viewer setup.

Run from this folder in PowerShell:
    powershell -ExecutionPolicy Bypass -File .\setup.ps1

It
  1. makes a private Python environment in .venv and installs the libraries,
  2. builds "Deep Field Viewer.exe", the small launcher Windows' "Open with" points at,
  3. adds a Start menu shortcut,
  4. adds Deep Field Viewer to the "Open with" list for image files (it does not
     change your default app; pick it there yourself if you want it).
Everything goes into your own user account; no administrator rights needed.

Options:
    -NoOpenWith   skip step 4
    -Uninstall    remove the shortcut and the "Open with" entry (then delete the folder)
#>
param([switch]$NoOpenWith, [switch]$Uninstall)

$ErrorActionPreference = 'Stop'
$App = 'Deep Field Viewer'
$Here = Split-Path -Parent $MyInvocation.MyCommand.Path
$Exe = Join-Path $Here "$App.exe"
$Shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) "$App.lnk"
$AppKey = "HKCU:\Software\Classes\Applications\$App.exe"
# every type formats.READ_EXTS lists (python packaging/filetypes.py prints them)
$Types = @(
    '.3fr', '.apng', '.arw', '.avif', '.blp', '.bmp', '.btf', '.bw', '.cr2', '.cr3', '.cur', '.dcr',
    '.dcx', '.dds', '.dib', '.dng', '.erf', '.exr', '.fit', '.fits', '.fts', '.gif', '.hdp', '.hdr',
    '.heic', '.heif', '.icns', '.ico', '.im', '.j2c', '.j2k', '.jfif', '.jls', '.jp2', '.jpc',
    '.jpe', '.jpeg', '.jpf', '.jpg', '.jpx', '.jxl', '.jxr', '.kdc', '.mrw', '.msp', '.nef', '.nrw',
    '.orf', '.pam', '.pbm', '.pcd', '.pcx', '.pef', '.pfm', '.pgm', '.png', '.pnm', '.ppm', '.psb',
    '.psd', '.qoi', '.raf', '.ras', '.rgb', '.rw2', '.sgi', '.sr2', '.srf', '.srw', '.svg', '.tf8',
    '.tga', '.tif', '.tiff', '.wdp', '.webp', '.x3f', '.xbm', '.xpm'
)

function Step($text) { Write-Host "`n== $text" -ForegroundColor Cyan }

if ($Uninstall) {
    Remove-Item $Shortcut -ErrorAction SilentlyContinue
    Remove-Item $AppKey -Recurse -ErrorAction SilentlyContinue
    foreach ($t in $Types) {
        Remove-Item "HKCU:\Software\Classes\$t\OpenWithList\$App.exe" -Recurse -ErrorAction SilentlyContinue
    }
    Write-Host "Removed the Start menu shortcut and the Open with entry. You can now delete $Here."
    return
}

if ([Environment]::OSVersion.Platform -ne 'Win32NT' -or -not [Environment]::Is64BitOperatingSystem) {
    throw "Deep Field Viewer needs 64-bit Windows 10 or 11."
}

Step 'Finding Python 3.10 or newer'
$python = $null
foreach ($candidate in @(@('py', '-3'), @('python'), @('python3'))) {
    $cmd = Get-Command $candidate[0] -ErrorAction SilentlyContinue
    if (-not $cmd) { continue }
    $probe = @($candidate | Select-Object -Skip 1) + @('-c', 'import sys, struct; print(sys.version_info >= (3, 10) and struct.calcsize(''P'') == 8)')
    $ok = & $cmd.Source @probe 2>$null
    if ($ok -eq 'True') { $python = @($cmd.Source) + @($candidate | Select-Object -Skip 1); break }
}
if (-not $python) {
    throw ("No 64-bit Python 3.10+ found. Install it from https://www.python.org/downloads/ " +
           "(or run: winget install Python.Python.3.13), then run this script again.")
}
$pyExe = $python[0]; $pyArgs = @($python | Select-Object -Skip 1)
Write-Host ("Using " + (& $pyExe @pyArgs --version))

Step 'Creating the Python environment (.venv)'
$venvPy = Join-Path $Here '.venv\Scripts\python.exe'
if (-not (Test-Path $venvPy)) { & $pyExe @pyArgs -m venv (Join-Path $Here '.venv') }
& $venvPy -m pip install --disable-pip-version-check --upgrade pip | Out-Null
& $venvPy -m pip install --disable-pip-version-check -r (Join-Path $Here 'requirements.txt')
if ($LASTEXITCODE -ne 0) { throw 'Installing the Python libraries failed (see above).' }
& $venvPy -c "import numpy, tifffile, imagecodecs, pyvips, PySide6, PIL; print('libraries OK, libvips', pyvips.version(0), pyvips.version(1), pyvips.version(2))"
if ($LASTEXITCODE -ne 0) { throw 'The libraries installed but would not load (see above).' }

Step 'Building the native speed-ups (optional: needs Rust)'
try {
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Here 'native' | Join-Path -ChildPath 'build.ps1') -Optional
    if ($LASTEXITCODE -ne 0) { throw 'build failed' }
} catch {
    Write-Host "Skipped ($_). The app still works, it just builds its zoom levels more slowly." -ForegroundColor Yellow
}

Step "Building $App.exe"
$csc = @("$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe",
         "$env:WINDIR\Microsoft.NET\Framework\v4.0.30319\csc.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $csc) { throw 'The .NET Framework 4 compiler (csc.exe) is missing; it ships with Windows 10 and 11.' }
Push-Location $Here
try {
    & $csc /nologo /target:winexe /win32icon:icon.ico /r:System.Windows.Forms.dll "/out:$App.exe" launcher.cs
    if ($LASTEXITCODE -ne 0) { throw 'Building the launcher failed (see above).' }
} finally { Pop-Location }

Step 'Adding a Start menu shortcut'
$shell = New-Object -ComObject WScript.Shell
$lnk = $shell.CreateShortcut($Shortcut)
$lnk.TargetPath = $Exe
$lnk.WorkingDirectory = $Here
$lnk.IconLocation = (Join-Path $Here 'icon.ico') + ',0'
$lnk.Description = 'Fast viewer for huge images, with print and wallpaper cropping'
$lnk.Save()

if (-not $NoOpenWith) {
    Step 'Adding it to the "Open with" list for images'
    New-Item "$AppKey\shell\open\command" -Force | Out-Null
    Set-ItemProperty "$AppKey\shell\open\command" -Name '(default)' -Value "`"$Exe`" `"%1`""
    Set-ItemProperty $AppKey -Name 'FriendlyAppName' -Value $App
    New-Item "$AppKey\DefaultIcon" -Force | Out-Null
    Set-ItemProperty "$AppKey\DefaultIcon" -Name '(default)' -Value ((Join-Path $Here 'icon.ico') + ',0')
    New-Item "$AppKey\SupportedTypes" -Force | Out-Null
    foreach ($t in $Types) {
        Set-ItemProperty "$AppKey\SupportedTypes" -Name $t -Value ''
        New-Item "HKCU:\Software\Classes\$t\OpenWithList\$App.exe" -Force | Out-Null
    }
}

Write-Host "`nDone. Start it from the Start menu ($App), or right-click an image > Open with > $App." -ForegroundColor Green
Write-Host "To make it the default for a type, e.g. TIFFs: right-click a .tif > Open with > Choose another app > $App > Always."
