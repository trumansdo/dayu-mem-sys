<#
.SYNOPSIS
    大禹水利记忆网络 · 一键安装

.DESCRIPTION
    从 GitHub Releases 下载预编译包、解压、拉嵌入模型，装完直接能跑。

    默认装到 D:\Program Files\dayu-mem（需要管理员权限）。没有权限时
    脚本会提示改用 -InstallDir 指定一个可写位置，不会静默降级到别处——
    装到哪儿是用户该知道的事。

.EXAMPLE
    # 最简：一条命令
    irm https://github.com/trumansdo/dayu-mem-sys/releases/latest/download/install.ps1 | iex

.EXAMPLE
    # 指定目录 + 跳过模型（已有模型文件时）
    .\install.ps1 -InstallDir 'D:\apps\dayu' -SkipModel

.NOTES
    需要 PowerShell 5.1 或更高。Windows 10/11。
#>
[CmdletBinding()]
param(
    # 安装根目录。默认 D:\Program Files\dayu-mem
    [string]$InstallDir = 'D:\Program Files\dayu-mem',

    # cuda / cpu / auto。auto 会探测 nvidia-smi
    [ValidateSet('cuda', 'cpu', 'auto')]
    [string]$Backend = 'auto',

    # 版本号，如 v0.1.0。空则取 latest
    [string]$Version = '',

    # 跳过模型下载（模型已存在，或想自己放）
    [switch]$SkipModel,

    # 模型下载源。默认 hf-mirror.com（国内可用）
    [string]$ModelBaseUrl = 'https://hf-mirror.com',

    # 仓库
    [string]$Repo = 'trumansdo/dayu-mem-sys'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# ---- 输出helpers ----------------------------------------------------------
function Write-Step([string]$Msg) {
    Write-Host ''
    Write-Host "==> $Msg" -ForegroundColor Cyan
}
function Write-Ok([string]$Msg) {
    Write-Host "    $Msg" -ForegroundColor Green
}
function Write-Warn2([string]$Msg) {
    Write-Host "    $Msg" -ForegroundColor Yellow
}
function Write-Err2([string]$Msg) {
    Write-Host "    $Msg" -ForegroundColor Red
}

# ---- 1. 环境检查 ---------------------------------------------------------
Write-Step '检查环境'

if ($PSVersionTable.PSVersion.Major -lt 5) {
    throw "需要 PowerShell 5.1 或更高，当前 $($PSVersionTable.PSVersion)"
}
Write-Ok "PowerShell $($PSVersionTable.PSVersion)"

if (-not [Environment]::Is64BitOperatingSystem) {
    throw '需要 64 位 Windows'
}
Write-Ok 'Windows x64'

# ---- 2. 选后端 -----------------------------------------------------------
Write-Step '选择后端'

if ($Backend -eq 'auto') {
    $smi = Get-Command nvidia-smi -ErrorAction SilentlyContinue
    if ($null -ne $smi) {
        # nvidia-smi 存在不代表驱动可用，跑一次看退出码
        $null = & nvidia-smi --query-gpu=name --format=csv,noheader 2>$null
        if ($LASTEXITCODE -eq 0) {
            $Backend = 'cuda'
            Write-Ok '检测到 NVIDIA GPU，用 CUDA 版'
        } else {
            $Backend = 'cpu'
            Write-Warn2 'nvidia-smi 存在但调用失败，退回 CPU 版'
        }
    } else {
        $Backend = 'cpu'
        Write-Ok '未检测到 NVIDIA GPU，用 CPU 版'
    }
} else {
    Write-Ok "按参数指定：$Backend"
}

# ---- 3. 准备安装目录 -----------------------------------------------------
Write-Step "准备安装目录：$InstallDir"

if (Test-Path $InstallDir) {
    $existing = @(Get-ChildItem $InstallDir -Force -ErrorAction SilentlyContinue)
    if ($existing.Count -gt 0) {
        # 已有内容：只覆盖 bin/ 与 config.toml，保留 models/ 与 out/（用户数据）
        Write-Warn2 '目录已存在，将覆盖 bin/ 与 config.toml，保留 models/ 与 out/'
    }
}

try {
    $null = New-Item -ItemType Directory -Path $InstallDir -Force -ErrorAction Stop
} catch {
    Write-Err2 "无法创建 $InstallDir"
    Write-Err2 $_.Exception.Message
    Write-Err2 ''
    Write-Err2 '这通常是因为该路径需要管理员权限。两个办法：'
    Write-Err2 '  1. 以管理员身份重开 PowerShell，再跑一次'
    Write-Err2 "  2. 换一个可写目录：-InstallDir 'D:\apps\dayu'"
    throw
}
Write-Ok $InstallDir

# ---- 4. 下载发布包 -------------------------------------------------------
#
# latest 的资产名带具体版本号，不能拼。用 API 查真实文件名。
Write-Step '查询发布包'

$apiUrl = if ($Version) {
    "https://api.github.com/repos/$Repo/releases/tags/$Version"
} else {
    "https://api.github.com/repos/$Repo/releases/latest"
}

try {
    $headers = @{ 'User-Agent' = 'dayu-mem-installer' }
    $release = Invoke-RestMethod -Uri $apiUrl -Headers $headers -ErrorAction Stop
} catch {
    Write-Err2 "查询发布信息失败：$($_.Exception.Message)"
    Write-Err2 "URL: $apiUrl"
    Write-Err2 '如果你的网络访问 GitHub API 有问题，可以指定 -Version 或手动下载 zip。'
    throw
}

$tagName = $release.tag_name
Write-Ok "版本 $tagName"

$asset = $release.assets | Where-Object { $_.name -like "*win64-$Backend.zip" } | Select-Object -First 1
if ($null -eq $asset) {
    Write-Err2 "该版本没有 win64-$Backend 的包。可用的资产："
    $release.assets | ForEach-Object { Write-Err2 "  $($_.name)" }
    throw "找不到 $Backend 版发布包"
}

$zipPath = Join-Path $env:TEMP $asset.name
$sizeMb = [math]::Round($asset.size / 1MB, 1)
Write-Ok "$($asset.name)（$sizeMb MB）"

# 已下过且大小一致就复用——重跑安装脚本不该再花几分钟下载
$needDownload = $true
if (Test-Path $zipPath) {
    $existingSize = (Get-Item $zipPath).Length
    if ($existingSize -eq $asset.size) {
        Write-Ok '临时目录里已有完整包，跳过下载'
        $needDownload = $false
    } else {
        Remove-Item $zipPath -Force
    }
}

if ($needDownload) {
    Write-Step "下载到 $zipPath"
    $prevProgress = $ProgressPreference
    # Invoke-WebRequest 在 5.1 里带进度条会慢十倍
    $ProgressPreference = 'SilentlyContinue'
    try {
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zipPath -UseBasicParsing -ErrorAction Stop
    } catch {
        Write-Err2 "下载失败：$($_.Exception.Message)"
        Write-Err2 "URL: $($asset.browser_download_url)"
        Write-Err2 ''
        Write-Err2 '可以手动下载后放到：'
        Write-Err2 "  $zipPath"
        Write-Err2 '然后重跑本脚本，它会复用这个文件。'
        throw
    } finally {
        $ProgressPreference = $prevProgress
    }
    Write-Ok "已下载 $sizeMb MB"
}

# ---- 5. 解压 -------------------------------------------------------------
Write-Step '解压'

# zip 里有一层 dayu-mem-v<ver>-win64-<backend>/ 前缀，去掉这层再放
$extractTemp = Join-Path $env:TEMP "dayu-mem-extract-$([guid]::NewGuid().ToString('N').Substring(0,8))"
try {
    Expand-Archive -Path $zipPath -DestinationPath $extractTemp -Force
    $inner = Get-ChildItem $extractTemp -Directory | Select-Object -First 1
    if ($null -eq $inner) {
        throw "解压后没有目录，zip 结构异常：$zipPath"
    }
    # 只拷 bin/ config.toml models/README.md README.md LICENSE，不碰 models/ 里的模型
    $copyItems = @('bin', 'config.toml', 'models', 'README.md', 'LICENSE')
    foreach ($item in $copyItems) {
        $src = Join-Path $inner.FullName $item
        if (-not (Test-Path $src)) { continue }
        $dst = Join-Path $InstallDir $item
        if ($item -eq 'models') {
            # models/ 只补 README.md，不覆盖用户已下载的模型
            $null = New-Item -ItemType Directory -Path $dst -Force
            $srcReadme = Join-Path $src 'README.md'
            if (Test-Path $srcReadme) {
                Copy-Item $srcReadme -Destination (Join-Path $dst 'README.md') -Force
            }
        } else {
            Copy-Item $src -Destination $dst -Recurse -Force
        }
    }
    Write-Ok "已解压到 $InstallDir"
} finally {
    Remove-Item $extractTemp -Recurse -Force -ErrorAction SilentlyContinue
}

# ---- 6. 下载模型 ---------------------------------------------------------
$modelDir = Join-Path $InstallDir 'models'
$modelFile = Join-Path $modelDir 'Qwen3-Embedding-0.6B-Q8_0.gguf'

if ($SkipModel) {
    Write-Step '跳过模型下载（-SkipModel）'
    if (-not (Test-Path $modelFile)) {
        Write-Warn2 "注意：$modelFile 不存在，启动会失败"
    }
} elseif (Test-Path $modelFile) {
    $modelMb = [math]::Round((Get-Item $modelFile).Length / 1MB, 1)
    Write-Step "模型已存在（$modelMb MB），跳过下载"
} else {
    Write-Step '下载嵌入模型（约 640 MB）'

    $null = New-Item -ItemType Directory -Path $modelDir -Force
    $modelUrl = "$ModelBaseUrl/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/main/Qwen3-Embedding-0.6B-Q8_0.gguf"
    $partial = "$modelFile.part"

    Write-Ok "源：$ModelBaseUrl"
    Write-Ok "目标：$modelFile"

    $prevProgress = $ProgressPreference
    $ProgressPreference = 'SilentlyContinue'
    try {
        # 下到 .part 再改名：中途 Ctrl+C 或断网时不会留下一个「看起来完整」的模型文件
        Invoke-WebRequest -Uri $modelUrl -OutFile $partial -UseBasicParsing -ErrorAction Stop
        Move-Item $partial $modelFile -Force
    } catch {
        Write-Err2 "模型下载失败：$($_.Exception.Message)"
        Write-Err2 ''
        Write-Err2 '手动下载：'
        Write-Err2 "  $modelUrl"
        Write-Err2 '放到：'
        Write-Err2 "  $modelFile"
        Write-Err2 '然后重跑本脚本（会跳过已存在的模型）。'
        Remove-Item $partial -Force -ErrorAction SilentlyContinue
        throw
    } finally {
        $ProgressPreference = $prevProgress
    }

    $modelMb = [math]::Round((Get-Item $modelFile).Length / 1MB, 1)
    Write-Ok "已下载 $modelMb MB"
}

# ---- 7. 完成 -------------------------------------------------------------
$serveExe = Join-Path $InstallDir 'bin\dayu-mem-serve.exe'
$cliExe = Join-Path $InstallDir 'bin\dayu-mem.exe'

Write-Host ''
Write-Host '安装完成' -ForegroundColor Green
Write-Host ''
Write-Host "  安装目录  $InstallDir"
Write-Host "  启动服务  $serveExe"
Write-Host "  命令行    $cliExe"
Write-Host ''
Write-Host '下一步：' -ForegroundColor Cyan
Write-Host ''
Write-Host "  $serveExe"
Write-Host ''
Write-Host '  然后浏览器打开 http://127.0.0.1:7788'
Write-Host ''
Write-Host '  日志在 <安装目录>\logs\，库在 <安装目录>\out\serve-store\' -ForegroundColor DarkGray
Write-Host ''
