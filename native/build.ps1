<#
Builds dfv_kernels.dll (next to imaging.py) from native\kernels.c with the
Microsoft C compiler. Needs "Desktop development with C++" / VS Build Tools.
The app works without the DLL, just loads a little slower.

    powershell -ExecutionPolicy Bypass -File native\build.ps1 [-Quiet]

Exits 0 with a note when no compiler is installed and -Optional is given.
#>
param([switch]$Optional, [switch]$Quiet)
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = if (Test-Path $vswhere) {
    & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
$vcvars = if ($vs) { Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat' }
if (-not $vcvars -or -not (Test-Path $vcvars)) {
    $msg = 'No Microsoft C compiler found: skipping dfv_kernels.dll (the app falls back to a slower built-in routine).'
    if ($Optional) { Write-Host $msg; exit 0 }
    throw $msg
}
$obj = Join-Path $Root 'build\native'
New-Item -ItemType Directory -Force $obj | Out-Null
$src = Join-Path $PSScriptRoot 'kernels.c'
$dll = Join-Path $Root 'dfv_kernels.dll'
$cmd = "`"$vcvars`" >nul && cl /nologo /O2 /W3 /LD /MT `"$src`" /Fo`"$obj\\`" /Fe`"$dll`" /link /NOLOGO /IMPLIB:`"$obj\dfv_kernels.lib`""
$out = cmd /c $cmd 2>&1
if ($LASTEXITCODE -ne 0) { $out | Write-Host; throw 'Compiling dfv_kernels.dll failed' }
if (-not $Quiet) { Write-Host "Built $dll ($((Get-Item $dll).Length) bytes)" }
