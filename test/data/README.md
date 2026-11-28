# test/data/ —— 数据资产

跨运行存活，分层复用。**删除后果按子目录不同**。

```
data/
├── corpus/l1/            语料源（corpus-gen 产出，入库）
├── datasets/main.json    派生数据集（10 万条记忆 + 30 查询，不入库）
├── scenarios/            场景 JSON（pi-1-week / pi-1-month / pi-1-year …，不入库）
├── longterm/main.tdb     长期全链路库（不入库）
├── longterm/main.history.jsonl  每轮冒烟的统计快照（入库）
├── cache/<key>.jsonl     向量缓存（不入库，重算要花钱或算力）
├── snapshots/            长期库备份（不入库）
└── logs/                 长期库的日志与指标（不入库）
```

## 各目录的来源与删除代价

| 目录 | 谁产生 | 能删吗 | 删了怎么办 |
|:--|:--|:--|:--|
| `corpus/l1/` | `corpus-gen` crate | ❌ 不能 | 是正式测试资产，入库 |
| `datasets/` | `cargo xt tools gen-dataset` | ✅ 能 | 重跑生成器，秒级 |
| `scenarios/` | `cargo xt tools scenario-gen` | ✅ 能 | 从源 jsonl 重新生成，分钟级 |
| `longterm/` | `cargo xt smoke longterm` | ⚠️ 谨慎 | `--reset` 重建，历史基线丢失 |
| `cache/` | `harness.embed_cached` | ⚠️ 谨慎 | 重算要花 API 钱或本地算力 |
| `snapshots/` | `cargo xt smoke longterm --reset` | ✅ 能 | 只是备份 |
| `logs/` | 各场景 | ✅ 能 | 无价值 |

## 为什么数据集不入库

`datasets/main.json` 是 10.9 MB 的派生 JSON。它的源是
`test/verification/src/corpus.rs` + `corpus_data.rs` + `tools/gen_dataset.rs`，
三者改了就要重跑生成器（`sourceHash` 会变，加载时直接报错提醒）。

把派生 JSON 塞进版本库只会让 diff 变成几万行噪声，而且和源文件不一致时更难发现。

## 为什么缓存单独一层

缓存键 = `后端-模型-维度-数据集-来源哈希`。换模型或改语料都会自动换代，旧文件可以删。

但它不入库：单个文件几百 MB，且完全可由脚本重建。只是重建代价可能是几十美元的 API 费用，所以**别随手删**。
