#!/bin/bash
# 5 组配置并行跑 pi-1-month
#
# 为什么并行在 shell 而不是 matrix.rs 内部：
# matrix 的顺序循环在 14 核机器上只用一个核，5 组要跑 200 分钟。
# 拆成 5 个独立进程后，每组独占一个核，总时间等于最慢的那组。
#
# 为什么嵌入统一走 LM Studio：
# 模型固定，配置差异才能归因。实测 10 路并发与单路同耗时
# （LM Studio 内部批处理），所以嵌入不是瓶颈——瓶颈在 dayu 内部的
# 切分/建球/写库，那部分才是并行要解决的。
#
# 用法：
#   ./test/verification/scripts/run-matrix.sh              # 跑全部 5 组
#   ./test/verification/scripts/run-matrix.sh baseline     # 只跑一组
#   PARALLEL=3 ./test/verification/scripts/run-matrix.sh   # 限制并发数

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
BIN="$ROOT/target/release/dayu-cli.exe"
SCENARIO="$ROOT/test/scenarios/pi-1-month.json"
BASE_CFG="$ROOT/config/visual.toml"
STAMP="$(date +%Y%m%d-%H%M%S)"
OUT="$ROOT/test/artifacts/$STAMP-matrix"
PARALLEL="${PARALLEL:-5}"

[[ -x "$BIN" ]] || { echo "缺少 $BIN，先 ./build.sh build"; exit 1; }
[[ -f "$SCENARIO" ]] || { echo "缺少 $SCENARIO，先 ./build.sh test-run -- tools scenario-gen"; exit 1; }

mkdir -p "$OUT"

# ---------- 5 组配置 ----------
#
# 挑这 5 组是因为它们分别扰动水结算系统里耦合最强的三个维度：
#   - 时间（衰减基准）
#   - 预算（总水量）
#   - 结构（合并阈值）
# 其他参数（如 start_top_n）影响面小，留到第二轮。
#
# `ball_stability_decay_days` 是衰减的**基准天数**：球强度按
# `exp(-age / decay_days)` 衰减。默认 365 天意味着一年后剩 37%。
# 60 天 → 两个月后剩 37%；3650 天 → 十年后还剩 76%。
declare -A COMBOS=(
    [baseline]=""
    [fast-decay]="ball_stability_decay_days = 60.0"
    [slow-decay]="ball_stability_decay_days = 3650.0"
    [big-budget]="total_water_budget = 20.0"
    [aggressive-merge]="[merge]
write_threshold = 0.72"
)

run_one() {
    local name="$1" override="$2"
    local dir="$OUT/$name"
    mkdir -p "$dir"

    # 配置 = visual.toml（http + qwen3）+ 本组覆盖
    # 用 _base 指回 visual.toml 而不是复制内容，改基准配置时所有组同步
    {
        echo "_base = \"$(cygpath -w "$BASE_CFG" | sed 's/\\/\\\\/g')\""
        [[ -n "$override" ]] && echo "$override"
    } > "$dir/config.toml"

    local t0=$(date +%s)
    echo "[$name] 开始"
    RUST_LOG=warn "$BIN" \
        --config "$(cygpath -w "$dir/config.toml")" \
        --store "$(cygpath -w "$dir/db.tdb")" \
        scenario \
        --input "$(cygpath -w "$SCENARIO")" \
        --out "$(cygpath -w "$dir/result.json")" \
        --rebuild \
        > "$dir/run.log" 2>&1
    local rc=$?
    local secs=$(( $(date +%s) - t0 ))

    if [[ $rc -eq 0 ]]; then
        echo "[$name] 完成 ${secs}s"
    else
        echo "[$name] 失败 rc=$rc（${secs}s），见 $dir/run.log"
    fi
    echo "$secs" > "$dir/elapsed.txt"
    return $rc
}

# ---------- 调度 ----------
NAMES=("$@")
if [[ ${#NAMES[@]} -eq 0 ]]; then
    NAMES=(baseline fast-decay slow-decay big-budget aggressive-merge)
fi

echo "输出目录：$OUT"
echo "并行度：$PARALLEL"
echo

running=0
pids=()
for name in "${NAMES[@]}"; do
    override="${COMBOS[$name]:-}"
    if [[ -z "${COMBOS[$name]+set}" ]]; then
        echo "未知配置：$name（可选：${!COMBOS[*]}）"
        continue
    fi
    run_one "$name" "$override" &
    pids+=($!)
    running=$((running + 1))
    if [[ $running -ge $PARALLEL ]]; then
        wait "${pids[0]}"
        pids=("${pids[@]:1}")
        running=$((running - 1))
    fi
done
wait

# ---------- 汇总 ----------
echo
echo "=== 汇总 ==="
printf '%-18s %-8s %-8s %-10s %-10s %-8s\n' 配置 耗时 命中 命中率 平均ms 库MB
for name in "${NAMES[@]}"; do
    r="$OUT/$name/result.json"
    [[ -f "$r" ]] || { printf '%-18s %s\n' "$name" "无结果"; continue; }
    python - "$r" "$OUT/$name" <<'PY'
import json, sys, os
p, d = sys.argv[1], sys.argv[2]
r = json.load(open(p, encoding='utf-8'))
m = r.get('meta', {})
secs = open(os.path.join(d, 'elapsed.txt')).read().strip() if os.path.exists(os.path.join(d, 'elapsed.txt')) else '?'
db = sum(os.path.getsize(os.path.join(d, f)) for f in os.listdir(d) if f.startswith('db.tdb'))
print('%-18s %-8s %-8s %-10s %-10s %-8.1f' % (
    os.path.basename(d), secs + 's',
    '%s/%s' % (m.get('hit_count', 0), m.get('query_count', 0)),
    '%.3f' % m.get('hit_rate', 0.0),
    '%.0f' % m.get('avg_recall_ms', 0.0),
    db / 1024 / 1024,
))
PY
done
echo
echo "结果在 $OUT"
