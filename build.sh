#!/usr/bin/env bash
# 唯一构建入口：转发给 build.ps1。
#
# 为什么禁止直接调 cargo：
#   cygwin bash 会把 PATH 里的 `D:/x` 重写成 `D:\dev_program\cygwin64\x`，
#   cargo 的子进程找不到 MSVC 的 link.exe / mspdbcore.dll。`build.ps1` 显式
#   重建 PATH + INCLUDE + LIB 解决这个问题。
#
# 为什么必须统一 target 目录：
#   bash 直调 cargo 用默认 `dayu-mem-sys/target`，build.ps1 用 `D:\lt`。
#   两套目录 + 两套编译器（cygwin gcc vs MSVC）→ cargo fingerprint 完全不同
#   → 每次切换都全量重编。实测 `target/` 堆到 57 GB、`D:\lt` 14 GB，
#   llama-cpp-sys-2 在两个目录各编译了 4 遍。
#
# 用法：
#   ./build.sh check
#   ./build.sh test-ws
#   ./build.sh clippy
#   ./build.sh eval
set -euo pipefail
cd "$(dirname "$0")"
exec pwsh -NoProfile -File ./build.ps1 "$@"
