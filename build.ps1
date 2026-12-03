# Build helper for MSVC builds (PowerShell version).
#
# Why pwsh: cygwin bash rewrites PATH entries (D:/x -> D:\dev_program\cygwin64\x),
# so cargo's child processes cannot find MSVC link.exe / mspdbcore.dll.
#
# Why CARGO_TARGET_DIR is overridden to <repo>/target: 不改就默认这个位置，
# 这里显式写出来只是为了让下面 TMP/TEMP 的路径推导有依据。
#
# Usage:
#   pwsh -NoProfile -File build.ps1 check       # cargo check -p dayu-embedding --features gguf
#   pwsh -NoProfile -File build.ps1 check-ws    # cargo check --workspace
#   pwsh -NoProfile -File build.ps1 test        # cargo test -p dayu-embedding --features gguf
#   pwsh -NoProfile -File build.ps1 test-ws     # cargo test --workspace --exclude dayu-cli
#   pwsh -NoProfile -File build.ps1 clippy      # cargo clippy --workspace --all-targets -D warnings
#   pwsh -NoProfile -File build.ps1 locomo-starts # 起始球 vs 端到端归因（docs/13 §16）
#   pwsh -NoProfile -File build.ps1 build       # cargo build -p dayu-embedding --features gguf
#   pwsh -NoProfile -File build.ps1 example     # run the gguf_demo example

# 注意：这里**不能**用 [Parameter(...)] / [ValidateSet(...)]。
#
# 一旦脚本带上这些属性，PowerShell 就把它当成 advanced script，开始
# 解析 `--xxx` 形式的参数——`cargo xt tools scenario-gen --out foo` 里的
# `--out` 会被当成 PowerShell 自己的 `-OutVariable` 而报错：
#
#   Parameter cannot be processed because the parameter name 'out' is
#   ambiguous. Possible matches include: -OutVariable -OutBuffer.
#
# 去掉属性后，`$Rest` 就是原样的字符串数组，`--out` 能完整传给子命令。
param(
    [string]$Task = ''
)

# `$Rest` 从 `$args` 取：param 里不能声明 `[Parameter(ValueFromRemainingArguments)]`
# （见上方注释），所以剩下的位置参数只能走内置的 `$args`。
$Rest = $args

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
    # CUDA 运行时 DLL（cudart64_12.dll / ggml-cuda.dll 依赖）。
    # 默认 feature 是 gguf-cuda，构建产物和测试可执行文件都动态依赖它；
    # 不在这里加，测试会以 0xc0000135 STATUS_DLL_NOT_FOUND 直接退出。
    'C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA\v12.8\bin'
    "$VsRoot\VC\Tools\MSVC\$MsvcVer\bin\HostX64\x64"
) -join ';'

$env:CARGO_HOME         = 'D:\dev_program\rust\.cargo'
$env:LIBCLANG_PATH      = 'D:\Program Files\LLVM\bin'

# 临时文件全部落在仓库内，不在盘根堆垃圾。
# 为什么要自己指定：默认走 %LOCALAPPDATA%\Temp，但 cl.exe / rustc / cc 的
# 中间文件会在那里留一堆 .tmpXXXXXX，且不好定位。放 target/tmp 的好处是
# 跟着 target 一起被 `cargo clean` 或手动删除，不会散落在系统临时目录。
$TmpDir = Join-Path $PSScriptRoot 'target\tmp'
if (-not (Test-Path $TmpDir)) { New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null }
$env:TMP                = $TmpDir
$env:TEMP               = $TmpDir

# target 目录就在仓库内（cargo 默认位置）。
#
# 曾经外置到 D:\lt，理由是「cl.exe 的 c1xx.dll 会用 -Fo 路径派生临时文件
# 路径，仓库内 target/debug/deps/<长哈希>.o 会让总长度超 MAX_PATH，
# c1xx.dll 加载失败（D8050）」。但把临时文件也指向 target/tmp 后，
# 这个推导路径变短了，实测不再撞限。
#
# 如果将来真的又撞 MAX_PATH，优先考虑在 Windows 开启长路径支持
# （组策略 Computer Configuration > Administrative Templates > System >
# Filesystem > Enable Win32 long paths），而不是再把 target 搬到盘根。
$env:CARGO_TARGET_DIR   = Join-Path $PSScriptRoot 'target'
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

# llama.cpp 的 `ggml_backend_load_all()` 只在「可执行文件所在目录」和
# `GGML_BACKEND_PATH` 里找后端动态库。`cargo test` 的 exe 落在
# `target/debug/deps/`，而 `ggml-cuda.dll` 在 `target/release/`——
# 不指路的话 CUDA 后端根本不会被加载，`llama-cpp-sys-2` 的 feature
# 测试会以「CUDA backend not loaded」失败。
$env:GGML_BACKEND_PATH = Join-Path $PSScriptRoot 'target\release'
# 默认清空，让 CMake 自己选 generator（Windows 上通常是 Visual Studio）。
# 但**允许外部覆盖**：某些环境下 MSBuild 的 CUDA 任务工厂加载失败
# （`MSB4175: 未能加载 XamlTaskFactory`），只能改用 Ninja。
if (-not $env:DAYU_KEEP_CMAKE_GENERATOR) {
    $env:CMAKE_GENERATOR = $null
    $env:CMAKE_MAKE_PROGRAM = $null
}

Set-Location 'D:\code_space\rust\ztool\dayu-mem-sys'

switch ($Task) {
    'check'    { cargo check -p dayu-embedding --features gguf }
    'check-ws' { cargo check --workspace }
    # Jev-Style 决策模型后端（llama-cpp-2 + slot logits）
    'check-judge' { cargo check -p dayu-judge --features decision-model --all-targets }
    'test-judge'  { cargo test -p dayu-judge --features decision-model -- @Rest }
    # Jev-Style 探针：看不同输入下的选项概率分布（调参用）
    'probe'    { cargo run -p dayu-judge --features decision-model --example probe_decision -- @Rest }
    # 第四层对照实验：纯余弦规则 vs 决策模型
    'compare'  { cargo run -p dayu-judge --features decision-model --example judge_compare -- @Rest }
    # 端到端：生成语料 → 写入（含判别）→ 召回 → 校验
    # 带 `judge-decision`：同一个二进制能跑 DAYU_JUDGE=off / rule / decision_model 三种模式
    'corpus-eval' { cargo run -p dayu-core --features gguf,judge-decision --example corpus_eval -- @Rest }
    'test'     { cargo test -p dayu-embedding --features gguf }
    'test-ws'  { cargo test --workspace --exclude dayu-cli }
    # Rust 化测试系统：单元测试 + 场景入口
    # dayu-verification 依赖 dayu-storage（zstd），与 dayu-cli 同样需要在 build.ps1
    # 修复过的 PATH/INCLUDE/LIB 下链接，直接 cargo 会因 UCRT 符号不匹配失败。
    'test-rust' { cargo test -p dayu-verification -- @Rest }
    'test-run'  { cargo run -p dayu-verification -- @Rest }
    # 透传：在 build.ps1 修复过的环境里跑任意 cargo 命令
    #
    # 用法（必须把整个命令当一个字符串传，否则 PowerShell 会把 -p 之类
    # 当成 build.ps1 自己的参数）：
    #   ./build.sh cargo 'test -p dayu-config --test default_toml'
    #
    # 存在的理由：bash 直调 cargo 会因 PATH 重写找不到 link.exe，
    # 而给每个 crate 都开一个 task 不可持续。
    'cargo'     { Invoke-Expression ('cargo ' + ($Rest -join ' ')) }
    'clippy'   { cargo clippy --workspace --all-targets -- -D warnings }
    'build'    { cargo build -p dayu-embedding --features gguf }
    'example'  { cargo run -p dayu-embedding --features gguf --example gguf_demo }
    'eval'     { cargo run -p dayu-core --features gguf --example maxsim_eval -- @Rest }
    'locomo-starts' { cargo run -p dayu-core --features gguf --example locomo_starts -- @Rest }
    'diag'     { cargo run -p dayu-core --features gguf --example scale_diag -- @Rest }
    'serve'    { cargo build -p dayu-serve --release --features gguf }
    'serve-gguf' { cargo check -p dayu-serve --features gguf }
    default {
        Write-Host 'Usage: build.ps1 [check|check-ws|check-judge|test|test-ws|test-judge|test-rust|test-run|cargo|probe|compare|corpus-eval|clippy|build|example|eval|locomo-starts|diag|serve|serve-gguf]'
        exit 1
    }
}

exit $LASTEXITCODE
