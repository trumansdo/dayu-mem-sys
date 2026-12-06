#!/usr/bin/env bash
# 手工构建前端产物到 web/dist。
#
# 入口是 `just web`——直接跑本脚本也行，但任务表里记一个就够了。
#
# ⚠️ 日常**不需要**跑这个：`cargo build -p dayu-mem-serve --features embedded-frontend`
# 会由 `crates/dayu-mem-serve/build.rs` 自动完成同样的三步（含 mtime 增量判断）。
# 本脚本只用于单独调试前端构建、或在不编 Rust 后端的情况下刷新 dist。
#
# 注意：build.rs 里的逻辑与本脚本等价。改了一边记得同步另一边——之所以没让
# build.rs 直接调用本脚本，是因为 Windows 上裸 `bash` 会解析到 WSL 的 bash，
# 而 WSL 访问不了 `D:\` 路径、也可能缺 `/bin/bash`（实测报 execvpe 失败）。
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

# three.js 是运行时动态 import 的，必须随 dist 一起拷走。
# `node_modules/` 不入库，新 clone 的仓库里没有——不装就卡在第 3 步。
if [[ ! -f node_modules/three/build/three.module.js ]]; then
    echo "[0/3] npm install（three.js 缺失）"
    npm install --no-audit --no-fund
fi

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
