@echo off
REM 构建 dayu-serve（含 GGUF 嵌入后端）。
REM
REM 三个环境要点：
REM   1. cmake 用 Windows 原生版（D:\dev_program\cmake-*）。cygwin 的
REM      /usr/bin/cmake 是 POSIX 构建，没有 "Visual Studio 17 2022" 生成器。
REM   2. 生成器改用 Ninja。MSBuild 的 VS 生成器在本机有两个问题：
REM      - src/llama.cpp 与 src/models/llama.cpp 同名 obj 冲突（MSB8027）
REM      - 并行时 c1xx 报 `无法找到 mspdbcore.dll`（C1356）
REM      两者都会连带触发 `C1060: 编译器的堆空间不足`。
REM   3. 必须 vcvars64：BuildTools 装在 D 盘，cmake 靠注册表找不到它。
set "PATH=D:\dev_program\cmake-3.27.7-windows-x86_64\bin;D:\dev_program\miniforge3\Scripts;D:\dev_program\rust\.cargo\bin;%PATH%"
set "CMAKE=D:\dev_program\cmake-3.27.7-windows-x86_64\bin\cmake.exe"
set "CMAKE_GENERATOR=Ninja"
set "CMAKE_BUILD_PARALLEL_LEVEL=4"
call "D:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul
cd /d D:\code_space\rust\ztool\dayu-mem-sys
cargo %*
