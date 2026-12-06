# 串行跑 b/c/d/e 四组配置对比（a-baseline 已完成）
#
# 串行而非并行：5 个 serve 各加载 610MB 模型 + 独立 CUDA context，
# 并行时争用同一块 GPU，实测 2400s 都跑不完 300 轮。
# 串行每组约 230s，4 组约 15 分钟。

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path (Split-Path (Split-Path $PSScriptRoot)))

$env:GGML_BACKEND_PATH = (Resolve-Path .\target\release).Path
$Scen = 'test/scenarios/pi-1-month.json'
$Limit = 300

$groups = @(
    @{ name = 'b-tight-budget'; port = 8851 },
    @{ name = 'c-loose-budget'; port = 8852 },
    @{ name = 'd-multi-start';  port = 8853 },
    @{ name = 'e-fast-decay';   port = 8854 }
)

foreach ($g in $groups) {
    $dir = "test\artifacts\exp\$($g.name)"
    Remove-Item -Recurse -Force "$dir\store" -ErrorAction SilentlyContinue
    Remove-Item -Force "$dir\replay.json" -ErrorAction SilentlyContinue

    $serveArgs = @('--preset', 'eval', '--config', "config\exp\$($g.name).toml",
                   '--listen', "127.0.0.1:$($g.port)", '--store-dir', "$dir\store")
    $p = Start-Process -FilePath ".\target\release\dayu-mem-serve.exe" -ArgumentList $serveArgs `
        -RedirectStandardOutput "$dir\serve.log" -RedirectStandardError "$dir\serve.err.log" `
        -WindowStyle Hidden -PassThru

    # 等服务就绪（模型加载 + 首次 CUDA 初始化约 15s）
    $ok = $false
    for ($i = 0; $i -lt 90; $i++) {
        Start-Sleep -Seconds 1
        try {
            $null = Invoke-RestMethod ("http://127.0.0.1:" + $g.port + "/admin/health") -TimeoutSec 2
            $ok = $true
            break
        } catch { }
    }
    if (-not $ok) {
        Write-Host "[$($g.name)] 服务未就绪，跳过"
        if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
        continue
    }

    $replayArgs = @('packages\dayu-dsh-plugin\bin\replay.mjs', '--scenario', $Scen,
                    '--url', ("http://127.0.0.1:" + $g.port), '--out', $dir,
                    '--session-id', ("exp-" + $g.name), '--limit', "$Limit")
    & node @replayArgs *> "$dir\replay.log"

    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
    Write-Host "[$($g.name)] 完成"
}

Write-Host ""
Write-Host "========== 汇总 =========="
foreach ($n in @('a-baseline', 'b-tight-budget', 'c-loose-budget', 'd-multi-start', 'e-fast-decay')) {
    $f = "test\artifacts\exp\$n\replay.json"
    if (Test-Path $f) {
        $j = Get-Content $f -Raw | ConvertFrom-Json
        $avgInj = ($j.turns | ForEach-Object { "$($_.injected)".Length } | Measure-Object -Average).Average
        Write-Host ("{0,-16} 召回 {1,6:N1}ms  归档 {2,6:N1}ms  注入 {3,5:N0}字" -f `
            $n, $j.recall_ms_avg, $j.archive_ms_avg, $avgInj)
    } else {
        Write-Host ("{0,-16} 缺失" -f $n)
    }
}
