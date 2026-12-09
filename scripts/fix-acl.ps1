# 修复仓库内文件的 ACL 继承
#
# ## 问题
#
# 通过某些工具（沙箱化进程、低完整性级别运行的程序）写出的文件，ACL 不是
# 从父目录继承的，而是显式写入的，形如：
#
#   NULL SID:(DENY)(Rc,REA,X,DC)
#   NT AUTHORITY\Authenticated Users:(DENY)(RD,WD,AD,REA,WEA,X,DC,WA)
#   TRUMAN\Truma:(DENY)(RD,REA,X)
#   BUILTIN\Administrators:(R,W,D,WDAC,WO)
#   TRUMAN\Truma:(Rc,S,RA)
#
# 关键在两条 DENY：`NULL SID:(DENY)(Rc,DC)` 连 READ_CONTROL 都拒，
# `Truma:(DENY)(RD,REA,X)` 直接拒读。后果：
#
# - Zed / VS Code 的文件树不显示这些文件（列目录时拿不到访问权）
# - 普通 `git status` 可能报权限错误
# - 但 Windows 资源管理器（提权 shell）看得见，所以表现成「我这里有、你那没有」
#
# ## 修法
#
# `icacls <path> /reset /T` 把 ACL 恢复成从父目录继承。之后权限完全由
# 仓库根目录的 ACL 决定，不再有单文件例外。
#
# ## 用法
#
#   pwsh -NoProfile -File scripts/fix-acl.ps1            # 修复并报告
#   pwsh -NoProfile -File scripts/fix-acl.ps1 -Check     # 只检查，不改
#
# 注意：`target/` 与 `.git/` 被跳过——前者是构建产物（几万个文件，重置很慢
# 且无意义），后者有自己的权限约定。

[CmdletBinding()]
param(
    [switch]$Check
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

# 要扫描的顶层目录。`target` 与 `.git` 显式排除。
#
# 新增目录必须加进来——`agent-extensions` 曾经是 `extensions` + `packages`，
# 改名后这个列表没跟着改，导致插件目录里的文件一直没被扫描，
# 用户「看不到文档」时才暴露。
$scanDirs = @(
    'crates', 'docs', 'test', 'scripts', 'web', 'config', 'models', '.cargo',
    'agent-extensions'
)

function Get-ProblemPaths {
    param([string]$Root)

    $bad = [System.Collections.Generic.List[string]]::new()

    # 判据一：`AreAccessRulesProtected`。为 true 表示该对象的 ACL **不从父目录继承**，
    # 而是显式写入的——只有这种才会带上 `NULL SID:(DENY)(Rc,...)` 这类拒绝项。
    #
    # 不要用「输出里有没有 DENY」来判断：继承来的 ACE 也可能带 (DENY)，
    # 但那是父目录统一制定的策略，不是污染。
    #
    # 判据二：显式 DENY 且拒绝 READ_DATA / READ_CONTROL。继承标志为 false
    # 也不代表安全——父目录本身可能已经被污染，子文件「正常继承」了一个
    # 只有 owner 能读的 ACL（表现为 `-rw-------+`，非 owner 完全读不到）。
    function Test-BadAcl {
        param([string]$Path)
        $acl = Get-Acl $Path -ErrorAction SilentlyContinue
        if (-not $acl) { return $false }
        if ($acl.AreAccessRulesProtected) { return $true }

        foreach ($ace in $acl.Access) {
            if ($ace.AccessControlType -ne 'Deny') { continue }
            $rights = $ace.FileSystemRights.ToString()
            if ($rights -match 'ReadData|Read|FullControl') { return $true }
        }
        return $false
    }

    foreach ($d in $scanDirs) {
        $full = Join-Path $Root $d
        if (-not (Test-Path $full)) { continue }

        # 目录本身也要查——它的 ACL 被子文件继承，只修子文件治标不治本
        if (Test-BadAcl $full) { $bad.Add($full) }

        Get-ChildItem -Path $full -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object {
            if (Test-BadAcl $_.FullName) { $bad.Add($_.FullName) }
        }
    }

    # 仓库根下的散装文件（Cargo.toml / justfile 等）
    foreach ($f in Get-ChildItem -Path $Root -File -Force) {
        if (Test-BadAcl $f.FullName) { $bad.Add($f.FullName) }
    }

    return $bad
}

$bad = Get-ProblemPaths -Root $repo

if ($bad.Count -eq 0) {
    Write-Host "✅ 没有发现非继承 ACL 的文件"
    exit 0
}

Write-Host "发现 $($bad.Count) 个 ACL 异常对象："
$bad | Select-Object -First 20 | ForEach-Object { Write-Host "  $_" }
if ($bad.Count -gt 20) { Write-Host "  ...（还有 $($bad.Count - 20) 个）" }

if ($Check) {
    Write-Host "`n（-Check 模式，未修改任何文件）"
    exit 1
}

Write-Host "`n开始重置 ACL..."
$failed = 0
foreach ($p in $bad) {
    $out = & cmd /c "icacls `"$p`" /reset /T /C /Q 2>&1"
    if ($out -match 'Failed processing [1-9]') {
        Write-Warning "重置失败: $p"
        $failed++
    }
}

if ($failed -eq 0) {
    Write-Host "✅ 已重置 $($bad.Count) 个对象，全部成功"
} else {
    Write-Warning "⚠️ $failed 个对象重置失败，可能需要管理员权限"
    exit 1
}
