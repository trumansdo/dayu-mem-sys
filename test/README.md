# test/ —— 验证套件

四类资产严格分离，各自独立演进：

```
test/
├── verification/   可执行逻辑（crate `dayu-verification`）
├── data/           数据资产（跨运行复用）
├── config/         配置（基础 + 后端差异 + 场景声明）
└── runs/           运行产物（每次运行一个自包含目录）
```

**一句话**：代码是工具，数据是输入，配置是参数，产物是输出。四者不交叉。

## 目录

```
test/
├── README.md
│
├── verification/                crate `dayu-verification`
│   ├── Cargo.toml
│   └── src/
│       ├── main.rs              入口（clap 子命令：smoke/bench/eval/scenario/tools）
│       ├── lib.rs               库入口
│       ├── paths.rs             路径约定（唯一来源）
│       ├── config.rs            TOML 分层合并 + 场景声明解析
│       ├── cache.rs             向量缓存（JSONL，append-only）
│       ├── stats.rs             cos / 分位数 / 符号检验
│       ├── harness.rs           Core 初始化、嵌入、批量建图
│       ├── dataset.rs           数据集加载 + sourceHash 校验
│       ├── corpus.rs            语料展开 + 建图规则
│       ├── corpus_data.rs       人工语料本体（纯数据）
│       ├── synth.rs             合成语料生成（分层话题簇）
│       ├── synth_data.rs        合成语料词表（纯数据）
│       │
│       ├── smoke/               L4 冒烟：有断言，可进 CI
│       │   ├── probe.rs             部署连通性（配置 / 库 / recall）
│       │   ├── smoke.rs             长期库全链路（球数单调、无孤儿管道）
│       │   └── merge_smoke.rs       合并链路（球数下降、管道不悬空）
│       │
│       ├── bench/               L4' 基准：无断言，只产数字
│       │   ├── scale.rs             规模 × 参数矩阵
│       │   ├── scale_density.rs     规模 × 密度
│       │   ├── relevance.rs         语义相关率
│       │   ├── matrix.rs            多后端对照
│       │   ├── offline.rs           离线汇总（读 runs/ 的产物）
│       │   ├── sweep.rs             参数扫描（OFAT）
│       │   ├── tune.rs              参数寻优
│       │   ├── synth_check.rs       合成语料的序关系校验
│       │   ├── dedupe_threshold.rs  去重阈值校准
│       │   ├── merge_write.rs       合并（写入侧）
│       │   ├── merge_offline.rs     合并（离线）
│       │   └── reinforce_check.rs   强化只作用于走过的管道
│       │
│       ├── eval/                L5 公开基准
│       │   ├── run_eval.rs          LoCoMo / LongMemEval 运行器
│       │   └── tune_eval.rs         评测参数寻优
│       │
│       ├── scenario/            L5' 场景测试
│       │   └── matrix.rs            多场景批量跑 + 汇总
│       │
│       └── tools/               一次性工具
│           ├── gen_dataset.rs       语料 → datasets/*.json
│           ├── scenario_gen.rs      对话历史 → 场景 JSON
│           └── scenario_queries.rs  补查询点
│
├── data/                        数据资产（跨运行存活）
│   ├── corpus/l1/               语料源（corpus-gen 产出）
│   ├── datasets/main.json       派生数据集（10 万条记忆 + 30 查询）
│   ├── scenarios/               场景 JSON（pi-1-week / pi-1-month / pi-1-year …）
│   ├── longterm/main.tdb        长期全链路库
│   ├── longterm/main.history.jsonl  每轮冒烟的统计快照
│   ├── cache/<key>.jsonl        向量缓存
│   └── snapshots/               长期库备份
│
├── logs/                        跨运行日志（只有长期库场景写这里）
│
├── config/                      配置
│   ├── base.toml                唯一完整配置
│   ├── onnx.toml / lms.toml / http.example.toml
│   ├── pi.toml                  场景测试用的 dayu 配置
│   └── scenarios/               场景声明（声明式，见下）
│       ├── smoke-probe.toml
│       ├── bench-scale.toml
│       ├── eval-locomo.toml
│       └── …
│
└── runs/                        运行产物（整目录可删）
    └── <时间戳>-<场景名>/
        ├── scenario.json        场景快照 + 判定结果
        ├── meta.json            脚本落盘的参数 / 断言 / 统计
        ├── result.json          结果（部分场景）
        ├── db/                  本次运行的库
        └── logs/                stdout / stderr
```

## 两种 logs 的边界

`test/` 下有两个 logs，判据只有一条：**日志的寿命等于它记录的库的寿命**。

| 位置 | 记录的库 | 寿命 | 谁写 |
|:--|:--|:--|:--|
| `artifacts/<时间戳>-<场景>/logs/` | `artifacts/<时间戳>-<场景>/db/` | 随 run 删 | `Harness::init` |
| `test/logs/` | `data/longterm/main.tdb` | 跨 run 累积 | `Harness::init_longterm` |

**为什么必须分开**：

- 普通场景每次建新库，日志跟着 run 走——删掉一个 run 目录就彻底干净，
  不会在别处留孤儿文件。
- 长期库固定复用，日志必须累积才能看出趋势（球数是否单调增长、失败率
  是否漂移）。如果每次覆盖，`smoke longterm` 就退化成一次性检查。

**这条约束怎么保证**：只有 `Harness::init_longterm` 调 `paths::log_dir()`。
新增场景一律用 `Harness::init`，天然写到 run 目录里。

## 产物目录里有什么

`new_artifact` 只建根目录，子目录由实际写入方按需创建：

| 场景 | 目录内容 | 为什么 |
|:--|:--|:--|
| 普通场景 | `db/` + `logs/` + `meta.json` | 本次运行有独立库和日志 |
| `smoke longterm` | 只有 `meta.json` | 库和日志都在固定位置 |

这样「目录里有什么」精确对应「这次运行产出了什么」——longterm 的目录
不会因为一个空的 `db/` 让人误以为它建了库。

## 怎么跑

```bash
cargo xt list                     # 列出所有场景
cargo xt smoke probe             # 跑一个冒烟
cargo xt bench scale             # 跑基准
cargo xt compare smoke-probe     # 对比历史运行
cargo xt info eval-locomo        # 看场景声明
```

**场景名就是命令**。参数在 `config/scenarios/<名字>.toml` 里，可读、可 diff、可复制。

`cargo xt` 是 `.cargo/config.toml` 里的别名（`run -q -p dayu-verification --`）。
但**链接必须走 `just test-run`**：全局 cargo 配置强制 `rust-lld`，而 `zstd-sys`
的 C 代码需要 MSVC 的 `link.exe` 才能找到 UCRT 静态库符号（`_cargo` 配方会
source `scripts/env.ps1` 用 `$env:RUSTFLAGS` 覆盖链接器）。所以实际命令是
`just test-run smoke probe`。

## 场景声明

一个场景 = 一个 TOML 文件。它声明「跑哪个脚本、传什么参数、怎么判定通过」。

```toml
# config/scenarios/smoke-probe.toml
[meta]
name = "smoke-probe"
kind = "smoke"                          # smoke | bench | eval | scenario
desc = "部署守门员：配置解析 / 库 open / 建球 / 一次 recall 全链路"

[run]
profile = "onnx"
args = ["--profile", "onnx"]

[assert]
exit_code = 0
require_checks = true                   # 要求 meta.json 里有断言列表
```

**`[assert]` 段的存在与否，就是「冒烟」和「基准」的边界**。

这条边界以前靠目录名承载（`bin/` 有断言、`lab/` 没有）。目录名不该承载语义——现在它是一个字段。

| 场景类型 | 有没有 `[assert]` | 能进 CI |
|:--|:--|:--|
| `smoke` | 有（`require_checks = true`） | 能，失败即红 |
| `bench` | 只有 `exit_code` | 不能，产出数字 |
| `eval` | 只有 `exit_code` | 不能，跑几十分钟 |
| `scenario` | 只有 `exit_code` | 不能，同上 |

## 执行流程

`runner` 对四种场景走同一条路：

```
读场景 toml → 校验（kind / script / args）
  → 建 runs/<时间戳>-<场景名>/{db,logs}
  → 写 scenario.json（场景快照 + git commit）
  → 注入 DAYU_RUN_DIR，spawn 脚本
  → 收集 stdout/stderr 到 logs/
  → 按 [assert] 判定，写回 scenario.json
  → 失败时退出码非 0，并把日志尾部打出来
```

脚本侧的配合只有一个约定：产物通过 `paths.newRun()` 拿目录，它会优先用 `DAYU_RUN_DIR`。

## 测试分层

从「离代码多近」到「离真实使用多近」，五层各管一件事，**不重复断言同一个东西**。

合计 252 个可枚举用例（`cargo test --all-features -- --list`），其中 19 个带 `#[ignore]`（需真模型或远程服务），默认 `cargo test --workspace` 跑 233 个全绿。

| 层 | 位置 | 用什么跑 | 关注点 | 数量 |
|:--|:--|:--|:--|--:|
| 1 单元 | `crates/*/src/**/*.rs` 的 `mod tests` | `cargo test` | 单个函数/分支，可访问私有 | 214 |
| 2 单模块契约 | `crates/*/tests/contract.rs` | `cargo test` | 只能用 `pub` API，断对外承诺 | 23 |
| 3 聚合用例 | `crates/dayu-core/tests/{e2e/,http_e2e.rs}` | `cargo test --features onnx` | 跨 crate 串起来的一条完整链路 | 12 |
| 4 冒烟 / 基准 | `test/src/smoke/`、`test/src/bench/` | `just test-run …` | 真实嵌入 + 真实库 | 3 + 13 |
| 5 评测 / 场景 | `test/src/eval/`、`test/src/scenario/` | 同上 | 公开数据集 / 真实对话历史 | 2 + 1 |

**1-3 在 crate 里，4-5 在 `test/` 里**。`test/` 现在也是 Rust（`dayu-verification` crate），
所以全部测试都在同一个编译器下：类型错在编译期暴露，而不是运行时。

早先 4-5 层是 cjs，因为它只能通过 napi 从进程外驱动核心。napi 绑定移除后，
那层间接不再必要——`test/` 直接 `use dayu_core`，不再需要跨进程适配层。

### 为什么 1 和 2 要分开

`src/` 里的测试能访问私有函数，改实现时它跟着一起改，因此**它证明不了对外承诺**。
`tests/` 是独立 crate，编译器强制只看 `pub`——写在那里的断言，调用方真的可以依赖。

这条边界会抓出真问题。比如 `dayu-storage` 的契约测试发现
`load_subgraph` 会把跨出深度边界的边一起返回（子图不闭合）：两个现有消费者都做了
防御跳过，所以之前没暴露，但任何新消费者只要假设「子图闭合」就会读到不存在的球。

### 为什么 4 和 5 要分开

冒烟跑几秒，评测跑几十分钟。混在一起会让「每轮都跑」变成不可能。

冒烟产出 pass/fail，评测产出数字。前者能进 CI，后者只能人工看趋势。

## 五条硬边界

**1. `data/` 与 `runs/` 是硬边界**

| | `data/` | `runs/` |
|:--|:--|:--|
| 跨运行 | 有价值 | 无价值 |
| 删除后果 | 丢长期数据 / 缓存重算（花钱） | 零损失 |
| 清理 | 手动，`snapshots/` 保护 | `rm -rf test/artifacts` |
| 产生者 | `smoke longterm`、`tools gen-dataset` | 所有场景 |

**2. 一次运行 = 一个自包含目录**

目录名即实验标签，`scenario.json` 记下场景声明、git commit、参数与判定。想知道某个数字怎么跑出来的，看那一个目录就够了。

**3. 长期库与规模测试分开**

| | `data/longterm/main.tdb` | `runs/*/db` |
|:--|:--|:--|
| 用途 | 模拟真实用户长期使用 | 单次实验的干净环境 |
| 写入 | 每轮追加一点 | 每次重建 |
| 断言 | 统计不变量（球数单调、无孤儿管道） | 参数扫描的精确数值 |

共用一个库会让两件事都坏掉：长期库反复写入后球数增长、管道稠密，规模测试数值不可复现；反过来十万球库塞进长期库，冒烟慢到没法每轮跑。

**4. 配置分层 + 逻辑抽公共**

改语料只改 `src/corpus_data.rs`，改展开/建图只改 `src/corpus.rs`，改数据集格式只改
`src/dataset.rs`，改缓存格式只改 `src/cache.rs`。`smoke/`、`bench/` 里的场景只写
自己关心的事——它们通过 `src/dataset.rs` 取数据。

**5. 数据从落地文件读，不现算**

`data/datasets/main.json` 是 `gen-dataset` 从人工语料生成的落地数据集（10 万条记忆 + 30 条查询，10.9 MB）。场景读它、取前缀，而不是每次自己展开语料：

```bash
just test-run tools gen-dataset main 100000    # 生成（改语料后必须重跑）
```

数据集头部记着 `sourceHash`——`corpus_data.rs` + `corpus.rs` + `gen_dataset.rs`
三个文件的 sha1。加载时比对，不一致直接报错。

```
数据集已过期：
  文件  sourceHash=374a412c（id=main，记忆 100000 条）
  当前  sourceHash=8a1b3f02（corpus.rs / corpus_data.rs / gen_dataset.rs 有改动）
```

不做「文件不存在就自动生成」：静默生成会让「改完语料忘了重跑」变成「测试用着旧数据但你以为是新的」。

生成器不含任何随机数，同参数重跑逐字节相同（`sha256sum` 可验证）。

## 向量缓存

缓存文件名 = `后端-模型-维度-数据集-来源哈希.jsonl`，文件第 1 行写同样的身份：

```
onnx-pizza-embed-zh-small-v1-512-main-374a412c.jsonl
```

加载时逐字段比对，不一致就抛错而不是静默重算（重算要花钱或算力，静默换掉测量条件更糟）。`preprocess` / `normalize` 也记在头里：以后给 query 加 instruction 前缀或关掉 L2 归一化，旧缓存会自动失效。

为什么不是一个大 JSON：旧实现每批（`chunk=64`）都把整个对象 `JSON.stringify` 重写一遍，7554 条要写 ~28 GB，10 万条要 ~3.9 TB。现在是 append-only，只写新增的那批；中途失败也只丢最后一批。

旧格式迁移：**已无迁移对象**。`test/data/cache/` 里只剩 `.jsonl` 新格式和一个
`.migrated-*` 备份，旧的 `<profile>.json` 全部转完。所以 `migrate-cache` 这个工具
连同它的 cjs 实现一起删了——留着只会让下一个人以为还有东西要迁。

**磁盘缓存只在测试工具里，核心路径不许有**。`crates/**` 每次都必须真的调嵌入模型。CI 有一条 `No Disk Cache In Core` 守着：`crates/**/*.rs` 出现 `CACHE_DIR` / `cache_path` / `cachePath` / `test/data/cache` 就红。

## 构建

```bash
# 本地 ONNX
cargo build -p dayu-napi --release --no-default-features --features onnx
cp target/release/dayu_napi.dll test/dayu_test.node
```

> ⚠️ `crates/dayu-napi` 已在 `24fdf4e` 移除。当前 `test/dayu_test.node` 是历史产物（仅 onnx feature）。
> 若需要 http 后端，得先恢复该 crate 或改用 `dayu-mem-serve` + HTTP 客户端。

本地 ONNX 还需要 ONNX Runtime 动态库；未设置 `ORT_DYLIB_PATH` 时 `harness.rs` 自动指向 `models/onnxruntime/lib/onnxruntime.dll`。

Rust 侧同理：`dayu_testkit::ensure_ort_dylib()` 在首次 `ort` 调用前补上同一个路径（条件是用户没自己设 `ORT_DYLIB_PATH`、且仓库里确实有这个 dll）。**必须在 `OnceLock`/`LazyLock` 初始化的最前面调用**——`ort` 只在建 Session 时读一次环境变量。

不加这一步会踩一个很难看的坑：`ort` 找不到 `ORT_DYLIB_PATH` 就退回系统 `PATH`，而系统里常有一个更旧的 `onnxruntime.dll`（本机是 1.17.1），报错是

```
ort 2.0.0-rc.15 is not compatible with the ONNX Runtime binary found at `onnxruntime.dll`;
expected version >= '1.31.x', but got '1.17.1'
```

——报错指向裸文件名 `onnxruntime.dll`，看不出是找错了文件，会误以为是版本装错。

模型目录 `models/infinilabs` 在 Windows 上必须是**目录联接（junction）**而不是 cygwin 符号链接：

```powershell
New-Item -ItemType Junction -Path 'models\infinilabs' -Target '<models_dir>/infinilabs'
```

cygwin 的 `ln -s` 生成的是带 `/cygdrive/...` 目标的链接，Rust（原生 Windows 二进制）`Path::exists()` 直接返回 false。这个坑曾经让所有 ONNX 用例「静默跳过」而看着全绿，所以现在改成**硬失败**。

## 清理

```bash
rm -rf test/artifacts                     # 所有运行产物（唯一一条规则）
rm -rf test/data/datasets            # 派生物，重跑生成器即可
rm -rf test/data/cache               # 向量缓存，重算要花钱/算力
```

`test/data/` 其余部分不要随手删——`longterm/main.tdb` 与 `main.history.jsonl` 是长期回归的基线。

## 什么入库、什么不入库

| 类型 | 入库 | 例 |
|:--|:--|:--|
| 源码 | ✅ | `verification/src/**/*.rs` |
| 配置（无密钥） | ✅ | `config/base.toml`、`lms.toml`、`onnx.toml`、`config/scenarios/*.toml` |
| 语料 | ✅ | `verification/src/corpus_data.rs`、`data/corpus/l1/` |
| 数据集 | ❌ | `data/datasets/*.json`（派生物） |
| 场景 JSON | ❌ | `data/scenarios/*.json`（派生物，29 MB/个） |
| 文档 | ✅ | `README.md`、`PROGRESS.md` |
| 含密钥的真实配置 | ❌ | `config/http.toml` |
| 数据库与缓存 | ❌ | `*.tdb`、`data/cache/*.jsonl` |
| 日志与指标 | ❌ | `logs/`、`*.log` |
| 构建产物 | ❌ | `target/` |
| 运行产物 | ❌ | `runs/` |

规则在仓库根的 `.gitignore`。两个容易踩的坑：

- `test/data/` 不能整个忽略，否则 `!test/data/main.history.jsonl` 这类例外规则失效（git 不会进入被忽略的目录）——所以写成 `test/data/*` + 白名单。
- `logs/` 是目录模式，挡不住 `serve.log` 这种同级单文件，得单独列。

## 已知限制

- 球 id 从 1 开始顺序分配这一假设成立的前提是「每次运行都是全新的库」，离线分析（`bench-relevance-rate`、`bench-compare`）依赖它。
- 语料是 375 条基础句铺到 N 个球，N 越大重复越多，因此 `precision@K` / `recall@K` 只能同规模比，不能跨规模比（跨规模用同领域率与余弦裕度）。
- `data/longterm/main.tdb` 是 onnx 512 维库；`http` / `lms` profile 无法直接跑长期库冒烟。
- `runs/` 与历史的 `out/` 同时被 `paths::list_runs()` 扫描，离线分析能看到重构前的旧数据（`legacy: true`）。
