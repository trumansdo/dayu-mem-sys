#!/usr/bin/env bash
# 打包 Linux 分发版：产出可直接上传 GitHub Releases 的 tar.gz。
#
# 用法：
#   bash scripts/dist.sh cuda    # 默认
#   bash scripts/dist.sh cpu
#
# 产物：
#   dist/dayu-mem-v<版本>-linux-x64-<backend>.tar.gz
#
# 布局与 Windows 版一致，见 scripts/dist.ps1 顶部注释。

set -euo pipefail

BACKEND="${1:-cuda}"
if [[ "$BACKEND" != "cuda" && "$BACKEND" != "cpu" ]]; then
    echo "Backend 只能是 cuda 或 cpu，收到：$BACKEND" >&2
    exit 1
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# ---- 1. 版本号 ----

VERSION="$(grep -m1 '^version[[:space:]]*=' "$ROOT/Cargo.toml" | sed -E 's/.*"(.+)".*/\1/')"
if [[ -z "$VERSION" ]]; then
    echo "读不到 [workspace.package] version" >&2
    exit 1
fi
echo "版本：$VERSION  后端：$BACKEND"

# ---- 2. 编译 ----
#
# source env.sh 而不是直接 cargo：它设 GGML_BACKEND_PATH，否则 CUDA 后端
# 运行时加载不到，静默降级到 CPU。
#
# embedded-frontend 必须显式开：它不在 dayu-mem-serve 的默认特性里。
# 开了这个特性后，`dayu-mem-serve/build.rs` 会自动把 `web/` 编成 wasm 并生成
# `web/dist`，所以这里不预先检查——刚 clone 下来的仓库本来就没有 dist。

FEAT_ARGS=()
if [[ "$BACKEND" == "cpu" ]]; then
    FEAT_ARGS=(--no-default-features --features http,onnx,gguf,embedded-frontend)
else
    FEAT_ARGS=(--features embedded-frontend)
fi

# shellcheck disable=SC1091
source "$ROOT/scripts/env.sh"

echo "编译中：cargo build --release -p dayu-mem-cli -p dayu-mem-serve ${FEAT_ARGS[*]:-}"
cargo build --release -p dayu-mem-cli -p dayu-mem-serve "${FEAT_ARGS[@]}"

# 编译后校验：build.rs 声称生成了 dist，磁盘上没东西就说明 embed 是空的。
if [[ ! -f "$ROOT/web/dist/index.html" ]]; then
    echo "web/dist 缺失。dayu-mem-serve/build.rs 应自动生成，检查 wasm32 target 与 wasm-bindgen-cli。" >&2
    exit 1
fi

# ---- 3. 组装目录 ----

NAME="dayu-mem-v${VERSION}-linux-x64-${BACKEND}"
OUT="$ROOT/dist/$NAME"
BIN="$OUT/bin"

rm -rf "$OUT"
mkdir -p "$BIN" "$OUT/models"

for f in dayu-mem dayu-mem-serve; do
    if [[ ! -f "$ROOT/target/release/$f" ]]; then
        echo "找不到产物：target/release/$f" >&2
        exit 1
    fi
done

cp "$ROOT/target/release/dayu-mem" "$BIN/"
cp "$ROOT/target/release/dayu-mem-serve" "$BIN/"

# ---- 4. 生成 config.toml ----

SRC_TOML="$ROOT/config/default.toml"
DST_TOML="$OUT/config.toml"

if [[ ! -f "$SRC_TOML" ]]; then
    echo "找不到 $SRC_TOML" >&2
    exit 1
fi

# 用 bash 参数展开逐条替换；先 grep 确认片段存在，避免 default.toml
# 改过之后打包悄悄产出一份没改的配置。

TOML="$(cat "$SRC_TOML")"

# 后端必须是 gguf：发布包不带 ONNX 模型文件。这一条只断言不改——
# default.toml 被改回 onnx 时，宁可打包失败也不要发出跑不起来的配置。
if [[ "$TOML" != *'embedding_backend = "gguf"'* ]]; then
    echo "config/default.toml 的 embedding_backend 不是 gguf；发布包只支持 gguf 后端" >&2
    exit 1
fi

TOML="${TOML//embedding_gguf_path = \"\"/embedding_gguf_path = \"models\/Qwen3-Embedding-0.6B-Q8_0.gguf\"}"
TOML="${TOML//embedding_model_id = \"\"/embedding_model_id = \"Qwen\/Qwen3-Embedding-0.6B-Q8_0\"}"
TOML="${TOML//# embedding_dim = 1024/embedding_dim = 1024}"

# 确认三条都换到了
for expect in 'models/Qwen3-Embedding-0.6B-Q8_0.gguf' 'embedding_dim = 1024'; do
    if [[ "$TOML" != *"$expect"* ]]; then
        echo "替换失败，缺少：$expect" >&2
        exit 1
    fi
done

HEADER='# ============================================================
# 大禹水利记忆网络 · 运行配置
#
# 只需要改一处：embedding_gguf_path
#   把 GGUF 模型文件放进本目录下的 models/ 文件夹，文件名保持一致，
#   或者把下面这行改成你自己的绝对路径。
#
# 模型下载：
#   https://hf-mirror.com/Qwen/Qwen3-Embedding-0.6B-GGUF
#   选 Qwen3-Embedding-0.6B-Q8_0.gguf（约 640 MB）
#   （hf-mirror.com 是 huggingface.co 的国内镜像，内容相同）
#
# 没有 GPU 也能跑：gguf-cuda 版会自动降级到 CPU，只是慢一些。
# ============================================================

'
printf '%s%s' "$HEADER" "$TOML" > "$DST_TOML"

# ---- 5. 模型目录说明 ----

cat > "$OUT/models/README.md" <<'EOF'
# 模型文件放这里

下载（国内镜像）：
    https://hf-mirror.com/Qwen/Qwen3-Embedding-0.6B-GGUF

原站（需要能访问 huggingface.co）：
    https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF

需要的文件：`Qwen3-Embedding-0.6B-Q8_0.gguf`（约 640 MB）

放好后目录结构应该是：

    models/Qwen3-Embedding-0.6B-Q8_0.gguf

然后编辑上一层的 `config.toml`，确认这一行指向它：

    embedding_gguf_path = "models/Qwen3-Embedding-0.6B-Q8_0.gguf"

直接用安装脚本会自动下载模型，不需要手动做这些：

    curl -fsSL https://raw.githubusercontent.com/trumansdo/dayu-mem-sys/main/scripts/install.ps1 | pwsh -File -
EOF

# ---- 6. 文档 ----

for f in README.md LICENSE CHANGELOG.md; do
    [[ -f "$ROOT/$f" ]] && cp "$ROOT/$f" "$OUT/"
done

# ---- 7. 压缩 ----

TARBALL="$ROOT/dist/$NAME.tar.gz"
rm -f "$TARBALL"
tar czf "$TARBALL" -C "$ROOT/dist" "$NAME"

SIZE_MB=$(du -m "$TARBALL" | cut -f1)
echo ""
echo "打包完成：$TARBALL  (${SIZE_MB} MB)"
echo "上传：gh release upload v$VERSION \"$TARBALL\""
