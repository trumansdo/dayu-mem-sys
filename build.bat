@echo off
REM Build helper for MSVC builds without cygwin bash.
REM
REM Why cmd: cygwin bash rewrites PATH entries (D:/x -> D:\dev_program\cygwin64\x),
REM so cargo's child processes cannot find MSVC link.exe / mspdbcore.dll.
REM
REM Why CARGO_TARGET_DIR=D:\lt: cl.exe spawns c1xx.dll which creates temp files
REM under a path derived from -Fo. With the default long target dir the total
REM path exceeds MAX_PATH and c1xx.dll fails to load (D8050).
REM
REM Usage:
REM   build.bat check      cargo check -p dayu-embedding --features gguf
REM   build.bat check-ws   cargo check --workspace
REM   build.bat test       cargo test -p dayu-embedding --features gguf
REM   build.bat test-ws    cargo test --workspace --exclude dayu-cli
REM   build.bat build      cargo build -p dayu-embedding --features gguf
REM   build.bat example    run the gguf_demo example

setlocal

set "PATH=%SystemRoot%\System32;%SystemRoot%;%SystemRoot%\System32\Wbem"
set "PATH=%PATH%;D:\dev_program\rust\.cargo\bin"
set "PATH=%PATH%;D:\dev_program\cmake-3.27.7-windows-x86_64\bin"
set "PATH=%PATH%;D:\Program Files\LLVM\bin"

set "CARGO_HOME=D:\dev_program\rust\.cargo"
set "LIBCLANG_PATH=D:\Program Files\LLVM\bin"
set "TMP=D:\tmp"
set "TEMP=D:\tmp"
set "CARGO_TARGET_DIR=D:\lt"

set "VS_ROOT=D:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools"
set "MSVC_VER=14.40.33807"
set "SDK_ROOT=C:\Program Files (x86)\Windows Kits\10"
set "SDK_VER=10.0.22621.0"

set "PATH=%PATH%;%VS_ROOT%\VC\Tools\MSVC\%MSVC_VER%\bin\HostX64\x64"

set "INCLUDE=%VS_ROOT%\VC\Tools\MSVC\%MSVC_VER%\include"
set "INCLUDE=%INCLUDE%;%SDK_ROOT%\Include\%SDK_VER%\ucrt"
set "INCLUDE=%INCLUDE%;%SDK_ROOT%\Include\%SDK_VER%\shared"
set "INCLUDE=%INCLUDE%;%SDK_ROOT%\Include\%SDK_VER%\um"
set "INCLUDE=%INCLUDE%;%SDK_ROOT%\Include\%SDK_VER%\winrt"

set "LIB=%VS_ROOT%\VC\Tools\MSVC\%MSVC_VER%\lib\x64"
set "LIB=%LIB%;%SDK_ROOT%\Lib\%SDK_VER%\ucrt\x64"
set "LIB=%LIB%;%SDK_ROOT%\Lib\%SDK_VER%\um\x64"

set "CC="
set "CXX="
set "CMAKE_GENERATOR="
set "CMAKE_MAKE_PROGRAM="

if "%~1"=="" goto :usage
if /i "%~1"=="check" goto :check
if /i "%~1"=="check-ws" goto :check_ws
if /i "%~1"=="test" goto :test
if /i "%~1"=="test-ws" goto :test_ws
if /i "%~1"=="build" goto :build
if /i "%~1"=="build-release" goto :build_release
if /i "%~1"=="example" goto :example
goto :usage

:check
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo check -p dayu-embedding --features gguf
goto :eof

:check_ws
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo check --workspace
goto :eof

:test
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo test -p dayu-embedding --features gguf
goto :eof

:test_ws
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo test --workspace --exclude dayu-cli
goto :eof

:build_release
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo build --release -p dayu-serve --features gguf
if errorlevel 1 exit /b 1
goto :eof

:build
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo build -p dayu-embedding --features gguf
goto :eof

:example
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo run -p dayu-embedding --features gguf --example gguf_demo
goto :eof

:usage
echo Usage: build.bat [check^|check-ws^|test^|test-ws^|build^|example]
exit /b 1
