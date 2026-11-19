# Build helper for MSVC builds (PowerShell version).
#
# Why pwsh: cygwin bash rewrites PATH entries (D:/x -> D:\dev_program\cygwin64\x),
# so cargo's child processes cannot find MSVC link.exe / mspdbcore.dll.
#
# Why CARGO_TARGET_DIR=D:\lt: cl.exe spawns c1xx.dll which creates temp files
# under a path derived from -Fo. With the default long target dir the total
# path exceeds MAX_PATH and c1xx.dll fails to load (D8050).
#
# Usage:
#   pwsh -NoProfile -File build.ps1 check       # cargo check -p dayu-embedding --features gguf
#   pwsh -NoProfile -File build.ps1 check-ws    # cargo check --workspace
#   pwsh -NoProfile -File build.ps1 test        # cargo test -p dayu-embedding --features gguf
#   pwsh -NoProfile -File build.ps1 test-ws     # cargo test --workspace --exclude dayu-cli
#   pwsh -NoProfile -File build.ps1 build       # cargo build -p dayu-embedding --features gguf
#   pwsh -NoProfile -File build.ps1 example     # run the gguf_demo example

param(
    [Parameter(Position = 0)]
    [ValidateSet('check', 'check-ws', 'test', 'test-ws', 'build', 'example', 'eval', 'diag')]
    [string]$Task = '',
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$Rest
)

$ErrorActionPreference = 'Stop'

$VsRoot  = 'D:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools'
$MsvcVer = '14.40.33807'
$SdkRoot = 'C:\Program Files (x86)\Windows Kits\10'
$SdkVer  = '10.0.22621.0'

$env:PATH = @(
    "$env:SystemRoot\System32"
    $env:SystemRoot
    "$env:SystemRoot\System32\Wbem"
    'D:\dev_program\rust\.cargo\bin'
    'D:\dev_program\cmake-3.27.7-windows-x86_64\bin'
    'D:\Program Files\LLVM\bin'
    "$VsRoot\VC\Tools\MSVC\$MsvcVer\bin\HostX64\x64"
) -join ';'

$env:CARGO_HOME         = 'D:\dev_program\rust\.cargo'
$env:LIBCLANG_PATH      = 'D:\Program Files\LLVM\bin'
$env:TMP                = 'D:\tmp'
$env:TEMP               = 'D:\tmp'
$env:CARGO_TARGET_DIR   = 'D:\lt'
$env:INCLUDE = @(
    "$VsRoot\VC\Tools\MSVC\$MsvcVer\include"
    "$SdkRoot\Include\$SdkVer\ucrt"
    "$SdkRoot\Include\$SdkVer\shared"
    "$SdkRoot\Include\$SdkVer\um"
    "$SdkRoot\Include\$SdkVer\winrt"
) -join ';'
$env:LIB = @(
    "$VsRoot\VC\Tools\MSVC\$MsvcVer\lib\x64"
    "$SdkRoot\Lib\$SdkVer\ucrt\x64"
    "$SdkRoot\Lib\$SdkVer\um\x64"
) -join ';'
$env:CC = $null
$env:CXX = $null
$env:CMAKE_GENERATOR = $null
$env:CMAKE_MAKE_PROGRAM = $null

Set-Location 'D:\code_space\rust\ztool\dayu-mem-sys'

switch ($Task) {
    'check'    { cargo check -p dayu-embedding --features gguf }
    'check-ws' { cargo check --workspace }
    'test'     { cargo test -p dayu-embedding --features gguf }
    'test-ws'  { cargo test --workspace --exclude dayu-cli }
    'build'    { cargo build -p dayu-embedding --features gguf }
    'example'  { cargo run -p dayu-embedding --features gguf --example gguf_demo }
    'eval'     { cargo run -p dayu-core --features gguf --example maxsim_eval -- @Rest }
    'diag'     { cargo run -p dayu-core --features gguf --example scale_diag -- @Rest }
    default {
        Write-Host 'Usage: build.ps1 [check|check-ws|test|test-ws|build|example|eval]'
        exit 1
    }
}

exit $LASTEXITCODE
