# 只为 dayu-mem-sys 设置编译环境，然后执行传入的命令。
#
# 用法（由 justfile 调用）：
#   pwsh -NoProfile -File scripts/env.ps1 cargo check -p dayu-embedding
#
# 为什么需要这个脚本（而不是直接 cargo）：
#   cygwin bash 会把 PATH 里的 `D:/x` 重写成 `D:\dev_program\cygwin64\x`，
#   cargo 的子进程找不到 MSVC 的 link.exe / mspdbcore.dll。这里显式重建
#   PATH + INCLUDE + LIB。
#
# 为什么不用 param([Parameter(...)])：
#   一旦带上 advanced 参数属性，PowerShell 就把它当 advanced script 解析
#   `-p` / `--out` 这类参数，报 "parameter name 'out' is ambiguous.
#   Possible matches include: -OutVariable -OutBuffer"。
#   去掉属性后 `$args` 是原样的字符串数组，能完整传给子命令。

param()

# 不用 `param([string]$Cmd = '')`：
#
# `pwsh -File env.ps1 cargo run -p X -- tools` 时，`--` 被 PowerShell 自己
# 当作「停止解析参数」的标记吞掉，而剩下的位置参数在没有
# `[Parameter(Position=0)]` 声明时不会绑定给 `$Cmd`。
# 实测结果是 `$Cmd` 拿到 `cargo`，但 `$args` 里少了前面的 `cargo`，
# 最终 `& $Cmd @Rest` 变成 `& cargo ... tools`，`tools` 被当成 cmdlet 报错。
#
# 直接手取 `$args` 最稳：第一个是命令，其余原样转发。
if ($args.Count -eq 0) {
    Write-Host 'Usage: env.ps1 <command> [args...]'
    Write-Host '  e.g. env.ps1 cargo check -p dayu-embedding'
    exit 1
}

$Cmd  = [string]$args[0]
$Rest = @()
if ($args.Count -gt 1) {
    $Rest = @($args[1..($args.Count - 1)])
}

$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot

# ---- 工具链路径（本机固定，换机器需改这里）----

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
    # CUDA 运行时 DLL（cudart64_12.dll / ggml-cuda.dll 依赖）。
    # 默认 feature 是 gguf-cuda，构建产物和测试可执行文件都动态依赖它；
    # 不在这里加，测试会以 0xc0000135 STATUS_DLL_NOT_FOUND 直接退出。
    'C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA\v12.8\bin'
    "$VsRoot\VC\Tools\MSVC\$MsvcVer\bin\HostX64\x64"
) -join ';'

$env:CARGO_HOME    = 'D:\dev_program\rust\.cargo'
$env:LIBCLANG_PATH = 'D:\Program Files\LLVM\bin'

# ---- 临时文件落在仓库内 ----
#
# 默认走 %LOCALAPPDATA%\Temp，cl.exe / rustc / cc 的中间文件会在那里留一堆
# .tmpXXXXXX，不好定位也不好清理。放 target/tmp 的好处是跟着 target 一起
# 被 `cargo clean` 或手动删除。

$TmpDir = Join-Path $Root 'target\tmp'
if (-not (Test-Path $TmpDir)) {
    New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null
}
$env:TMP  = $TmpDir
$env:TEMP = $TmpDir

$env:CARGO_TARGET_DIR = Join-Path $Root 'target'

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

# 清空，避免继承到 cygwin 的 gcc 路径
$env:CC  = $null
$env:CXX = $null

# ---- ggml 后端库查找路径 ----
#
# llama.cpp 的 ggml_backend_load_all() 只在「可执行文件所在目录」和
# GGML_BACKEND_PATH 里找后端动态库（ggml-cuda.dll / ggml-vulkan.dll）。
#
# cargo test 的 exe 落在 target/debug/deps/，而 ggml-cuda.dll 在
# target/release/ —— 不指路的话 CUDA 后端根本不会被加载，程序静默降级到
# CPU（不报错，只是慢几十倍）。
#
# 同时指 release 和 debug：编错 profile 时也能找到，不会静默降级。
$env:GGML_BACKEND_PATH = @(
    (Join-Path $Root 'target\release')
    (Join-Path $Root 'target\debug')
) -join ';'

# ---- CMake generator ----
#
# 默认清空，让 CMake 自己选（Windows 上通常是 Visual Studio）。
# 但允许外部覆盖：某些环境下 MSBuild 的 CUDA 任务工厂加载失败
# （MSB4175: 未能加载 XamlTaskFactory），只能改用 Ninja：
#
#   $env:DAYU_KEEP_CMAKE_GENERATOR = '1'
#   $env:CMAKE_GENERATOR = 'Ninja'
#   $env:CMAKE_MAKE_PROGRAM = 'D:\dev_program\miniforge3\Scripts\ninja.exe'
if (-not $env:DAYU_KEEP_CMAKE_GENERATOR) {
    $env:CMAKE_GENERATOR    = $null
    $env:CMAKE_MAKE_PROGRAM = $null
}

Set-Location $Root

& $Cmd @Rest
exit $LASTEXITCODE
