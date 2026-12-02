# 五组配置并行回放
#
# 每组一个独立 serve 进程 + 独立库目录，端口 8850-8854。
# 场景与轮数完全相同（pi-1-month，前 N 轮），只有配置不同。
#
# 用法：.\test\verification\scripts\run-exp.ps1 [-Limit 300]

param(
    [int]$Limit = 300
)

$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
Set-Location $Root

$Out    = Join-Path $Root 'test\artifacts\exp'
$Serve  = Join-Path $Root 'target\release\dayu-serve.exe'
$Script = Join-Path $Root 'packages\dayu-dsh-plugin\bin\replay.mjs'
$Scen   = Join-Path $Root 'test\scenarios\pi-1-month.json'
$BinDir = Join-Path $Root 'target\release'

$env:GGML_BACKEND_PATH = $BinDir

$Groups = [ordered]@{
    'a-baseline'     = 8850
    'b-tight-budget' = 8851
    'c-loose-budget' = 8852
    'd-multi-start'  = 8853
    'e-fast-decay'   = 8854
}

if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
New-Item -ItemType Directory -Path $Out | Out-Null

# ---------- 1. 起五个 serve ----------
$serveProcs = @{}
foreach ($name in $Groups.Keys) {
    $port = $Groups[$name]
    $dir  = Join-Path $Out $name
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $cfg  = Join-Path $Root ("config\exp\" + $name + ".toml")
    $argl = @('--preset', 'eval', '--config', $cfg, '--listen', "127.0.0.1:$port", '--store-dir', (Join-Path $dir 'store'))
    $serveProcs[$name] = Start-Process -FilePath $Serve -ArgumentList $argl `
        -RedirectStandardOutput (Join-Path $dir 'serve.log') `
        -RedirectStandardError  (Join-Path $dir 'serve.err.log') `
        -WindowStyle Hidden -PassThru
}

# ---------- 2. 等端口就绪 ----------
$up = 0
for ($i = 0; $i -lt 90; $i++) {
    $up = 0
    foreach ($port in $Groups.Values) {
        try {
            $null = Invoke-RestMethod ("http://127.0.0.1:" + $port + "/admin/health") -TimeoutSec 2
            $up++
        } catch { }
    }
    if ($up -eq $Groups.Count) { break }
    Start-Sleep -Seconds 1
}
Write-Host ("服务就绪 {0}/{1}，开始回放，每组 {2} 轮" -f $up, $Groups.Count, $Limit)

# ---------- 3. 并行回放 ----------
$replayProcs = @{}
foreach ($name in $Groups.Keys) {
    $port = $Groups[$name]
    $dir  = Join-Path $Out $name
    $argl = @($Script, '--scenario', $Scen, '--url', ("http://127.0.0.1:" + $port), '--out', $dir, '--session-id', ("exp-" + $name), '--limit', "$Limit")
    $replayProcs[$name] = Start-Process -FilePath 'node' -ArgumentList $argl `
        -RedirectStandardOutput (Join-Path $dir 'replay.log') `
        -RedirectStandardError  (Join-Path $dir 'replay.err.log') `
        -WindowStyle Hidden -PassThru
}

foreach ($name in $replayProcs.Keys) {
    $replayProcs[$name].WaitForExit()
    Write-Host ("[{0}] 完成" -f $name)
}

# ---------- 4. 汇总 ----------
Write-Host ''
Write-Host '========== 汇总 =========='
foreach ($name in $Groups.Keys) {
    $log = Join-Path $Out ($name + '\replay.log')
    if (Test-Path $log) {
        $tail = ((Get-Content $log -Tail 3) -join ' | ')
        Write-Host ("{0,-16} {1}" -f $name, $tail)
    }
}

# ---------- 5. 关服务 ----------
Get-Process dayu-serve -ErrorAction SilentlyContinue | Stop-Process -Force
