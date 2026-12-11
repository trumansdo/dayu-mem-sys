# 打包 Windows 分发版：产出可直接上传 GitHub Releases 的 zip。
#
# 用法：
#   pwsh -NoProfile -File scripts/dist.ps1 cuda    # 默认
#   pwsh -NoProfile -File scripts/dist.ps1 cpu
#
# 产物：
#   dist/dayu-mem-v<版本>-win64-<backend>.zip
#
# 布局（用户解压后看到的样子）：
#   dayu-mem-v0.1.0-win64-cuda/
#   ├── bin/
#   │   ├── dayu-mem.exe
#   │   └── dayu-mem-serve.exe
#   ├── config.toml             ← 由 config/default.toml 生成，已改成 gguf 后端
#   ├── models/
#   │   └── README.md           ← 只说明去哪下模型，不带模型文件
#   ├── README.md
#   └── LICENSE
#
# 为什么不带模型文件：Qwen3-Embedding-0.6B-Q8_0 约 640 MB，每次 release
# 都传一遍太浪费。README 里给下载链接，用户自己放 models/ 下。

param(
    [string]$Backend = 'cuda'
)

$ErrorActionPreference = 'Stop'

if ($Backend -notin @('cuda', 'cpu')) {
    throw "Backend 只能是 cuda 或 cpu，收到：$Backend"
}

$Root = Split-Path -Parent $PSScriptRoot

# ---- 1. 版本号 ----

$verLine = Select-String -Path (Join-Path $Root 'Cargo.toml') `
    -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1
if (-not $verLine) {
    throw '读不到 [workspace.package] version'
}
$Version = $verLine.Matches.Groups[1].Value
Write-Host "版本：$Version  后端：$Backend" -ForegroundColor Cyan

# ---- 2. 编译 ----
#
# 复用 env.ps1：它已经把 PATH / INCLUDE / LIB / GGML_BACKEND_PATH 都设好了。
# 不重复一份环境准备，否则两处路径常量迟早不同步。
#
# embedded-frontend 必须显式开：它不在 dayu-mem-serve 的默认特性里。不开的话
# 发布的 exe 里根本没有前端页面，用户打开浏览器只能看到 404。
#
# 开了这个特性后，`dayu-mem-serve/build.rs` 会自动把 `web/` 编成 wasm 并生成
# `web/dist`，所以这里不预先检查——刚 clone 下来的仓库本来就没有 dist。

$FeatArgs = if ($Backend -eq 'cpu') {
    @('--no-default-features', '--features', 'http,onnx,gguf,embedded-frontend')
} else {
    @('--features', 'embedded-frontend')
}

$BuildArgs = @('build', '--release', '-p', 'dayu-mem-cli', '-p', 'dayu-mem-serve') + $FeatArgs

Write-Host "编译中：cargo $($BuildArgs -join ' ')" -ForegroundColor Cyan
& (Join-Path $PSScriptRoot 'env.ps1') cargo @BuildArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build 失败，退出码 $LASTEXITCODE"
}

# 编译后校验：build.rs 声称生成了 dist，磁盘上没东西就说明 embed 是空的。
$distDir = Join-Path $Root 'web\dist'
if (-not (Test-Path (Join-Path $distDir 'index.html'))) {
    throw "web/dist 缺失。dayu-mem-serve/build.rs 应自动生成，检查 wasm32 target 与 wasm-bindgen-cli 是否就绪。"
}

# ---- 3. 组装目录 ----

$Name = "dayu-mem-v$Version-win64-$Backend"
$Out  = Join-Path $Root "dist\$Name"
$Bin  = Join-Path $Out 'bin'

if (Test-Path $Out) {
    Remove-Item $Out -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $Bin | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $Out 'models') | Out-Null

# 两个 bin 的名字由各自 Cargo.toml 的 [[bin]] 决定，产物名即发布名，
# 不需要重命名。
$cliExe = Join-Path $Root 'target\release\dayu-mem.exe'
$srvExe = Join-Path $Root 'target\release\dayu-mem-serve.exe'
foreach ($p in $cliExe, $srvExe) {
    if (-not (Test-Path $p)) { throw "找不到产物：$p" }
}
Copy-Item $cliExe $Bin
Copy-Item $srvExe $Bin

# ---- 4. 生成 config.toml ----
#
# config/default.toml 是「全量清单」。这里把用户必需改的两处填成
# 发布包的实际布局，其余原样保留。
#
# 用文本替换而不是 TOML 解析再序列化：default.toml 的价值在于**注释**
# （每个值为什么是这个数），序列化会把这些注释全丢掉。

$srcToml = Join-Path $Root 'config\default.toml'
$dstToml = Join-Path $Out 'config.toml'
$toml = Get-Content $srcToml -Raw

# 后端必须是 gguf：发布包不带 ONNX 模型文件。这一条只断言不改——
# default.toml 被改回 onnx 时，宁可打包失败也不要发出跑不起来的配置。
if (-not $toml.Contains('embedding_backend = "gguf"')) {
    throw 'config/default.toml 的 embedding_backend 不是 gguf；发布包只支持 gguf 后端'
}

$replacements = @(
    @{
        From = 'embedding_gguf_path = ""'
        To   = 'embedding_gguf_path = "models/Qwen3-Embedding-0.6B-Q8_0.gguf"'
    }
    @{
        From = 'embedding_model_id = ""'
        To   = 'embedding_model_id = "Qwen/Qwen3-Embedding-0.6B-Q8_0"'
    }
    # 默认是注释掉的，发布版要显式打开
    @{
        From = '# embedding_dim = 1024'
        To   = 'embedding_dim = 1024'
    }
)

foreach ($r in $replacements) {
    if (-not $toml.Contains($r.From)) {
        throw "config/default.toml 里找不到预期片段：$($r.From)（default.toml 被改过？）"
    }
    $toml = $toml.Replace($r.From, $r.To)
}

# 在文件头加一段发布版说明，用户打开就知道该改哪里
$header = @"
# ============================================================
# 大禹水利记忆网络 · 运行配置
#
# 只需要改一处：embedding_gguf_path
#   把 GGUF 模型文件放进本目录下的 models/ 文件夹，文件名保持一致，
#   或者把下面这行改成你自己的绝对路径。
#
# 模型下载：
#   https://hf-mirror.com/Qwen/Qwen3-Embedding-0.6B-GGUF
#   选 Qwen3-Embedding-0.6B-Q8_0.gguf（约 640 MB）
#   （hf-mirror.com 是 huggingface.co 的国内镜像，内容相同）
#
# 没有 GPU 也能跑：gguf-cuda 版会自动降级到 CPU，只是慢一些。
# ============================================================

"@
Set-Content -Path $dstToml -Value ($header + $toml) -Encoding utf8 -NoNewline

# ---- 5. 模型目录说明 ----

$modelsReadme = @"
# 模型文件放这里

下载（国内镜像）：
    https://hf-mirror.com/Qwen/Qwen3-Embedding-0.6B-GGUF

原站（需要能访问 huggingface.co）：
    https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF

需要的文件：``Qwen3-Embedding-0.6B-Q8_0.gguf``（约 640 MB）

放好后目录结构应该是：

    models/Qwen3-Embedding-0.6B-Q8_0.gguf

然后编辑上一层的 ``config.toml``，确认这一行指向它：

    embedding_gguf_path = "models/Qwen3-Embedding-0.6B-Q8_0.gguf"

直接用安装脚本会自动下载模型，不需要手动做这些：

    irm https://github.com/trumansdo/dayu-mem-sys/releases/latest/download/install.ps1 | iex
"@
Set-Content -Path (Join-Path $Out 'models\README.md') -Value $modelsReadme -Encoding utf8

# ---- 6. 文档 ----

foreach ($f in 'README.md', 'LICENSE', 'CHANGELOG.md') {
    $p = Join-Path $Root $f
    if (Test-Path $p) {
        Copy-Item $p $Out
    }
}

# 安装脚本一并放进包：用户手动下载 zip 解压后也能直接跑它拉模型
$installSrc = Join-Path $Root 'scripts\install.ps1'
if (Test-Path $installSrc) {
    Copy-Item $installSrc (Join-Path $Out 'install.ps1')
}

# ---- 7. 压缩 ----

$Zip = Join-Path $Root "dist\$Name.zip"
if (Test-Path $Zip) {
    Remove-Item $Zip -Force
}
Compress-Archive -Path (Join-Path $Out '*') -DestinationPath $Zip -CompressionLevel Optimal

$sizeMB = [math]::Round((Get-Item $Zip).Length / 1MB, 1)
Write-Host ""
Write-Host "打包完成：$Zip  ($sizeMB MB)" -ForegroundColor Green
Write-Host "上传：gh release upload v$Version `"$Zip`"" -ForegroundColor DarkGray
