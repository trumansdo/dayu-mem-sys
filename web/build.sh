#!/usr/bin/env bash
# 构建前端产物到 web/dist
#
# 不用 trunk：本机没装，且 trunk 会引入一套额外的配置与哈希命名。
# `wasm-bindgen --target web` 的输出已经是浏览器可直接 import 的 ESM，
# 配合固定文件名反而让 `index.html` 与后端嵌入逻辑都更直白。
#
# 依赖：rustup target `wasm32-unknown-unknown`、`wasm-bindgen-cli`（版本需与
# Cargo.toml 里的 `wasm-bindgen` 一致，否则运行时报版本不匹配）。

set -euo pipefail
cd "$(dirname "$0")"

export PATH="/cygdrive/d/dev_program/rust/.cargo/bin:$PATH"

TARGET=wasm32-unknown-unknown
OUT=dist
# `web` 不在 workspace 成员里（要单独编到 wasm32，不能跟着主 workspace 走
# 默认的 host target），所以 target 目录是 `web/target`，产物名保留连字符。
WASM=target/$TARGET/release/dayu-web.wasm

echo "[1/3] cargo build"
cargo build -p dayu-web --target "$TARGET" --release

echo "[2/3] wasm-bindgen"
rm -rf "$OUT"
mkdir -p "$OUT"
wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT" \
    --out-name dayu-web \
    "$WASM"

echo "[3/3] 拷贝静态资源"
cp index.html "$OUT/"
cp styles.css "$OUT/"
cp node_modules/three/build/three.module.js "$OUT/"
# js/ 是运行时动态 import 的（Rust 侧 eval），不经 wasm-bindgen，
# 也不会被任何打包器收集——必须原样拷过去，漏了就是画布一片空白。
cp -r js "$OUT/"

echo "完成：$OUT/"
ls -1 "$OUT"
