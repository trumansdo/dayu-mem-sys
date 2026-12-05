#!/usr/bin/env bash
# 为 dayu-mem-sys 设置编译环境。Windows 侧对应 scripts/env.ps1。
#
# 用法：
#   source scripts/env.sh
#   # 之后直接 cargo check / cargo build 即可
#
# 或由 justfile 调用：
#   bash -uc 'source scripts/env.sh && exec cargo "$@"' -- <args>

set -euo pipefail

_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export CARGO_TARGET_DIR="$_ROOT/target"

# ---- ggml 后端库查找路径 ----
#
# llama.cpp 的 ggml_backend_load_all() 只在「可执行文件所在目录」和
# GGML_BACKEND_PATH 里找后端动态库（libggml-cuda.so / libggml-vulkan.so）。
#
# cargo test 的 exe 落在 target/debug/deps/，而 libggml-cuda.so 在
# target/release/ —— 不指路的话 CUDA 后端根本不会被加载，程序静默降级到
# CPU（不报错，只是慢几十倍）。
#
# 同时指 release 和 debug：编错 profile 时也能找到，不会静默降级。
export GGML_BACKEND_PATH="$_ROOT/target/release:$_ROOT/target/debug"
