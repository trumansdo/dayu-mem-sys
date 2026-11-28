#!/usr/bin/env bash
# LoCoMo 全通道消融：n=600 分层抽样，四组串行。
# 多向量归档每题约 10s（TriviumDB 每节点 payload 开销），n=600 是
# 「统计力 ±3.5pp」与「总时长 5 小时」的折中。
set -u
cd "$(dirname "$0")/../.."
export PATH="/cygdrive/d/dev_program/nvm/nodejs:$PATH"
LOG=test/memory-eval/_logs/ablation2.log
: > "$LOG"
run() {
  local tag="$1" set="$2"
  echo "### $tag  $(date +%H:%M:%S)" | tee -a "$LOG"
  node test/memory-eval/run-eval.cjs --dataset locomo --sample 600 --stratified \
    --workers 2 --config gguf --set "$set" --tag "lc-$tag" 2>&1 \
    | grep -E "Overall|dayu .* n=|失败" | tee -a "$LOG"
}
run n600-base "multivec.enabled=false"
run n600-lex  "multivec.enabled=false,lexical.enabled=true"
run n600-mv   "lexical.enabled=false"
run n600-both "lexical.enabled=true"
echo "### DONE $(date +%H:%M:%S)" | tee -a "$LOG"
