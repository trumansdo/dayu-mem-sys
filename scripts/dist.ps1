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
#   │   ├── dayu.exe            ← 由 dayu-cli.exe 重命名
#   │   └── dayu-serve.exe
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
# embedded-frontend 必须显式开：它不在 dayu-serve 的默认特性里。不开的话
# 发布的 exe 里根本没有前端页面，用户打开浏览器只能看到 404。
#
# 开了这个特性后，`dayu-serve/build.rs` 会自动把 `web/` 编成 wasm 并生成
# `web/dist`，所以这里不预先检查——刚 clone 下来的仓库本来就没有 dist。

$FeatArgs = if ($Backend -eq 'cpu') {
    @('--no-default-features', '--features', 'http,onnx,gguf,embedded-frontend')
} else {
    @('--features', 'embedded-frontend')
}

$BuildArgs = @('build', '--release', '-p', 'dayu-cli', '-p', 'dayu-serve') + $FeatArgs

Write-Host "编译中：cargo $($BuildArgs -join ' ')" -ForegroundColor Cyan
& (Join-Path $PSScriptRoot 'env.ps1') cargo @BuildArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build 失败，退出码 $LASTEXITCODE"
}

# 编译后校验：build.rs 声称生成了 dist，磁盘上没东西就说明 embed 是空的。
$distDir = Join-Path $Root 'web\dist'
if (-not (Test-Path (Join-Path $distDir 'index.html'))) {
    throw "web/dist 缺失。dayu-serve/build.rs 应自动生成，检查 wasm32 target 与 wasm-bindgen-cli 是否就绪。"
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

# dayu-cli 的 cargo 产物名是包名，但 clap 的 name 是 `dayu`。
# 重命名成 dayu.exe，用户敲起来自然。
$cliExe = Join-Path $Root 'target\release\dayu-cli.exe'
$srvExe = Join-Path $Root 'target\release\dayu-serve.exe'
foreach ($p in $cliExe, $srvExe) {
    if (-not (Test-Path $p)) { throw "找不到产物：$p" }
}
Copy-Item $cliExe (Join-Path $Bin 'dayu.exe')
Copy-Item $srvExe $Bin

# ---- 4. 生成 config.toml ----
#
# config/default.toml 是「全量清单」，但它的默认后端是 onnx（需要本地
# ONNX 模型文件，发布包不带）。这里改成 gguf + 相对路径，用户把模型放进
# models/ 就能跑。
#
# 用文本替换而不是 TOML 解析再序列化：default.toml 的价值在于**注释**
# （每个值为什么是这个数），序列化会把这些注释全丢掉。

$srcToml = Join-Path $Root 'config\default.toml'
$dstToml = Join-Path $Out 'config.toml'
$toml = Get-Content $srcToml -Raw

$replacements = @(
    @{
        From = 'embedding_backend = "onnx"'
        To   = 'embedding_backend = "gguf"'
    }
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
#   https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF
#   选 Qwen3-Embedding-0.6B-Q8_0.gguf（约 640 MB）
#
# 没有 GPU 也能跑：gguf-cuda 版会自动降级到 CPU，只是慢一些。
# ============================================================

"@
Set-Content -Path $dstToml -Value ($header + $toml) -Encoding utf8 -NoNewline

# ---- 5. 模型目录说明 ----

$modelsReadme = @"
# 模型文件放这里

下载：https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF

需要的文件：``Qwen3-Embedding-0.6B-Q8_0.gguf``（约 640 MB）

放好后目录结构应该是：

    models/Qwen3-Embedding-0.6B-Q8_0.gguf

然后编辑上一层的 ``config.toml``，确认这一行指向它：

    embedding_gguf_path = "models/Qwen3-Embedding-0.6B-Q8_0.gguf"
"@
Set-Content -Path (Join-Path $Out 'models\README.md') -Value $modelsReadme -Encoding utf8

# ---- 6. 文档 ----

foreach ($f in 'README.md', 'LICENSE', 'CHANGELOG.md') {
    $p = Join-Path $Root $f
    if (Test-Path $p) {
        Copy-Item $p $Out
    }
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
