# dayu-mem-sys 任务表
#
# 为什么用 just 而不是 xtask：
#   任务表是纯文本，改一行立即生效，不需要重新编译。
#
# 为什么任务表只写一份：
#   平台差异全部收在 _cargo 这一个 recipe 里（[windows] / [unix] 两个版本）。
#   其余 recipe 都通过 (_cargo ...) 调用，不关心自己跑在哪个平台。
#
# ============================================================================
# ⚠️ 参数引号风险（必读）
# ============================================================================
#
# just 的 `{{args}}` 展开是「空格拼接，不加引号」。也就是说：
#
#   _cargo *args:
#       pwsh -NoProfile -File scripts/env.ps1 cargo {{args}}
#
# 当 `args = ["a b", "c"]` 时，展开结果是 `a b c`（三个 token），
# 而不是 `"a b" c`（两个 token）。含空格的参数会被拆散。
#
# 两条规避原则：
#
#   1. 固定参数一律写成「一个 token 一个字符串」，不要写整串：
#        ✅ @just _cargo "check" "-p" "dayu-embedding" "--features" "gguf"
#        ❌ @just _cargo "check -p dayu-embedding --features gguf"
#      （后者能跑只是因为恰好没有空格；一旦路径含空格就散架）
#
#   2. `*args` 透传的 recipe（cargo / xt / eval / diag ...）由调用方负责
#      引号，行为与 cargo 本身一致：
#        just cargo build -p dayu-storage --release        # ✅ 无空格
#        just xt tools scenario-gen --out "my dir"          # ⚠️ 会散成两个
#        just xt tools scenario-gen --out '"my dir"'        # ✅ 显式加引号
#
# 不用 `quote()` 的原因：just 1.0 的 `quote()` 只在 shell 是 POSIX 时行为
# 正确，Windows 的 cmd.exe 下转义规则不同，反而更容易出错。保持「不加引号」
# 的朴素语义，比「有时加有时不加」可预测。

# just 默认用 `sh -cu` 执行 recipe，Windows 上没装 sh 就直接报
# 「could not find the shell `sh`」。这里显式指定两个平台的 shell。
set shell := ["sh", "-cu"]
set windows-shell := ["pwsh", "-NoProfile", "-Command"]

default:
    @just --list

# ==================== 平台入口 ====================

# Windows：pwsh 重建 PATH / INCLUDE / LIB 后执行
# 必须这样做的原因见 scripts/env.ps1 顶部注释。
[windows]
_cargo *args:
    @pwsh -NoProfile -File scripts/env.ps1 cargo {{args}}

# Linux：source 环境脚本后执行
[unix]
_cargo *args:
    @bash -uc 'source scripts/env.sh && exec cargo "$@"' -- {{args}}

# ==================== 检查 ====================

check:
    @just _cargo "check" "-p" "dayu-embedding" "--features" "gguf"

check-ws:
    @just _cargo "check" "--workspace"

check-judge:
    @just _cargo "check" "-p" "dayu-judge" "--features" "decision-model" "--all-targets"

serve-gguf:
    @just _cargo "check" "-p" "dayu-mem-serve" "--features" "gguf"

# ==================== 测试 ====================

test:
    @just _cargo "test" "-p" "dayu-embedding" "--features" "gguf"

test-ws:
    @just _cargo "test" "--workspace" "--exclude" "dayu-mem-cli"

test-judge:
    @just _cargo "test" "-p" "dayu-judge" "--features" "decision-model" "--"

# dayu-verification 依赖 dayu-storage（zstd），与 dayu-mem-cli 同样需要在
# env.ps1 修复过的 PATH/INCLUDE/LIB 下链接。
test-rust:
    @just _cargo "test" "-p" "dayu-verification" "--"

test-run *args:
    @just _cargo "run" "-p" "dayu-verification" "--" {{args}}

clippy:
    @just _cargo "clippy" "--workspace" "--all-targets" "--" "-D" "warnings"

# ==================== 环境 ====================

# 修复被沙箱化工具写坏的 ACL（表现：编辑器里看不到文件、git status 报权限错）
acl:
    pwsh -NoProfile -File scripts/fix-acl.ps1

# 只检查，不改
acl-check:
    pwsh -NoProfile -File scripts/fix-acl.ps1 -Check

# ==================== 构建 ====================

build:
    @just _cargo "build" "-p" "dayu-embedding" "--features" "gguf"

# 本地开发用的服务端二进制：带 gguf 嵌入 + 嵌入前端。
# 两个特性都要开：不开 embedded-frontend 就没有前端，默认预设也会退回 eval。
serve:
    @just _cargo "build" "-p" "dayu-mem-serve" "--release" "--features" "gguf,embedded-frontend"

# ==================== 示例 / 实验 ====================

example:
    @just _cargo "run" "-p" "dayu-embedding" "--features" "gguf" "--example" "gguf_demo"

# Jev-Style 探针：看不同输入下的选项概率分布（调参用）
probe *args:
    @just _cargo "run" "-p" "dayu-judge" "--features" "decision-model" "--example" "probe_decision" "--" {{args}}

# 第四层对照实验：纯余弦规则 vs 决策模型
compare *args:
    @just _cargo "run" "-p" "dayu-judge" "--features" "decision-model" "--example" "judge_compare" "--" {{args}}

# 端到端：生成语料 → 写入（含判别）→ 召回 → 校验
# 带 judge-decision：同一个二进制能跑 DAYU_JUDGE=off / rule / decision_model
corpus-eval *args:
    @just _cargo "run" "-p" "dayu-core" "--features" "gguf,judge-decision" "--example" "corpus_eval" "--" {{args}}

eval *args:
    @just _cargo "run" "-p" "dayu-core" "--features" "gguf" "--example" "maxsim_eval" "--" {{args}}

# 起始球 vs 端到端归因（docs/13 §16）
locomo-starts *args:
    @just _cargo "run" "-p" "dayu-core" "--features" "gguf" "--example" "locomo_starts" "--" {{args}}

diag *args:
    @just _cargo "run" "-p" "dayu-core" "--features" "gguf" "--example" "scale_diag" "--" {{args}}

# ==================== 前端 ====================
#
# 实现只有一份：`crates/dayu-mem-serve/build.rs`。它用 Rust 写全了三步
# （cargo build → wasm-bindgen → 拷静态资源），跨平台可靠——不能改成调
# bash 脚本：Windows 上裸 `bash` 会解析到 WSL 的，而 WSL 访问不了 `D:\`。
#
# 所以本任务就是带上 `embedded-frontend` 编一次后端，让 build script 干活。
# 它比对 `web/` 源码与 `web/dist/dayu-web_bg.wasm` 的 mtime，源没改就是
# 空操作（几秒），不会每次白等 30–60 秒。
[doc("确保 web/dist 是最新的（前端源没改时是空操作）")]
web:
    @just _cargo "build" "-p" "dayu-mem-serve" "--features" "embedded-frontend" "--quiet"

# ==================== 打包分发 ====================
#
# 产出可直接上传 GitHub Releases 的压缩包：
#   dist/dayu-mem-v<版本>-<平台>-<backend>.zip  (Windows)
#   dist/dayu-mem-v<版本>-<平台>-<backend>.tar.gz  (Linux)
#
# CUDA 版不能交叉编译（nvcc 的 -ccbin 只指向同平台 host 编译器），
# 所以 4 个包必须在 2 台机器上各编 2 次。
#
# 模型文件不进包（640 MB），用户在 models/ 下自己放。

dist:
    @just _dist "cuda"

dist-cpu:
    @just _dist "cpu"

[windows]
_dist backend:
    @pwsh -NoProfile -File scripts/dist.ps1 {{backend}}

[unix]
_dist backend:
    @bash scripts/dist.sh {{backend}}

# ==================== 透传 ====================

# 任意 cargo 命令
#   just cargo build -p dayu-storage --release
cargo *args:
    @just _cargo {{args}}

# 验证套件（等价 cargo xt）
#   just xt tools smoke
xt *args:
    @just _cargo "run" "-q" "-p" "dayu-verification" "--" {{args}}
