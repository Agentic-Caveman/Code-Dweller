# Build and run the launch-worker protocol tests for llama-tensor-concurrent-ar.patch.
#
# These compile against the PRODUCTION header the patch installs
# (ggml/src/ggml-cuda/ar-worker.hpp), not a copy of it, so they cannot drift
# from what ships.  No CUDA and no GPU are required: the patch injects the
# device binding as a callback specifically so the state machine compiles and
# runs standalone.
#
# Usage:
#   .\run-ar-worker-test.ps1                      # defaults to E:\_llamabuild
#   .\run-ar-worker-test.ps1 -LlamaSrc <path>     # any tree with the patch applied
#
# Run this after rebasing the patch onto a new llama.cpp base, before staging a
# runtime.  It is fast (seconds) and catches protocol regressions that the
# throughput/idle checks cannot see.
param(
    [string] $LlamaSrc = "E:\_llamabuild",
    [string] $VsRoot   = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools"
)

$ErrorActionPreference = "Stop"

$header = Join-Path $LlamaSrc "ggml\src\ggml-cuda\ar-worker.hpp"
if (-not (Test-Path $header)) {
    throw "ar-worker.hpp not found under $LlamaSrc -- is llama-tensor-concurrent-ar.patch applied?"
}

$vcvars = Join-Path $VsRoot "VC\Auxiliary\Build\vcvars64.bat"
if (-not (Test-Path $vcvars)) { throw "vcvars64.bat not found at $vcvars" }

cmd /c "`"$vcvars`" >nul 2>&1 && set" | ForEach-Object {
    if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($matches[1])" -Value $matches[2] }
}

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$src  = Join-Path $here "ar-worker-test.cpp"
$inc  = Join-Path $LlamaSrc "ggml\src\ggml-cuda"
$tmp  = Join-Path $env:TEMP "cd-ar-worker-test"
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
$exe  = Join-Path $tmp "ar-worker-test.exe"

Write-Output "header : $header"
Write-Output "test   : $src"

& cl.exe /nologo /std:c++17 /EHsc /O2 /W4 /D_CRT_SECURE_NO_WARNINGS `
    /I "$inc" $src /Fe:$exe /Fo:"$tmp\ar-worker-test.obj" 2>&1 | Select-Object -Last 20
if ($LASTEXITCODE -ne 0) { throw "compile failed" }

Write-Output "--- running ---"
& $exe
$rc = $LASTEXITCODE
Write-Output "exit code: $rc"
if ($rc -ne 0) { throw "worker protocol tests FAILED" }
