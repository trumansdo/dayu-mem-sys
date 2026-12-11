# AGENTS.md · 大禹水利记忆网络

面向在本仓库工作的 AI 与开发者。所有内容都能在代码或 `docs/` 里找到出处，
没有出处的判断不写进来。

---

## 1. 这是什么

一个长期记忆系统。核心隐喻是水利工程：

| 概念 | 代码里的名字 | 含义 |
|:--|:--|:--|
| 球 | `Ball` | 一条记忆。`size` 是强度，`activation` 是当前激活量 |
| 管道 | `Pipe` | 球与球之间的无向关联，权重 `w` |
| 水 | 激活量 | 注入时的流动介质，只在内存里流，不写库 |
| 流动 | `dayu_flow::flow` | 从起始球注水、逐跳传播，只点亮不写入 |
| 结算 | `dayu_flow::settle` | 流动结束后决定哪些球被想起、如何渲染成注入块 |

完整设计见 `docs/03-大禹水利记忆系统-设计说明文档.md` 与 `docs/01-概念确认条目表.md`。

---

## 2. 构建环境（Windows）

`scripts/env.ps1` 里硬编码了本机路径，**换机器必须改这里**：

```powershell
$VsRoot  = 'D:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools'
$MsvcVer = '14.40.33807'
$SdkRoot = 'C:\Program Files (x86)\Windows Kits\10'
$SdkVer  = '10.0.22621.0'
$env:LIBCLANG_PATH = 'D:\Program Files\LLVM\bin'
```

`env.ps1` 做四件事：设 `PATH`（MSVC link.exe）、`INCLUDE`、`LIB`、
`GGML_BACKEND_PATH`。**不设 `GGML_BACKEND_PATH` 的话，CUDA 后端会在运行时
静默降级到 CPU**——`ggml_backend_load_all()` 只在 exe 目录和这个变量里找
`ggml-cuda.dll`。

`GGML_BACKEND_PATH` 同时包含 `target/release` 与 `target/debug`，因为
`cargo test` 的 exe 在 `target/debug/deps/` 而 dll 在 `target/release/`。

Rust 1.94.1，edition 2024。

---

## 3. 构建与测试

**一律走 `just`，不要直接 `cargo`。** `just` 的每个任务都经过
`_cargo` 这个私有配方，它负责 `source scripts/env.ps1`。

```bash
just check          # cargo check -p dayu-embedding --features gguf
just check-ws       # cargo check --workspace
just test           # cargo test -p dayu-embedding --features gguf
just test-ws        # cargo test --workspace --exclude dayu-mem-cli
just test-rust      # cargo test -p dayu-verification
just test-run <args>  # cargo run -p dayu-verification -- <args>
just clippy         # cargo clippy --workspace --all-targets -- -D warnings
just build          # cargo build -p dayu-embedding --features gguf
just serve          # cargo build -p dayu-mem-serve --release --features gguf
just dist           # 打包 CUDA 版发布包
just dist-cpu       # 打包 CPU 版发布包
```

`dayu-mem-cli` 被排除在 `test-ws` 之外，原因见第 7 节第 1 条。

其他实验性任务（`justfile` 里都有定义）：`probe`（判别器选项概率分布）、
`compare`（余弦规则 vs 决策模型）、`corpus-eval`（端到端语料评测）、
`example`（GGUF 演示）。

---

## 4. crate 分层

依赖方向严格单向，上层不反向依赖下层。

```
dayu-domain        领域类型 + 所有抽象 trait。零业务逻辑，不依赖任何 dayu crate
  ├── dayu-storage      TriviumStorage（TriviumDB 三模引擎，唯一实现）
  ├── dayu-embedding    GGUF / ONNX / LMStudio / Hash 四种后端
  ├── dayu-lexical      BM25 词面索引持久化
  ├── dayu-chunk        文本切分
  ├── dayu-config       TOML → ConfigSnapshot → arc-swap 热更新
  ├── dayu-observability 指标 / 日志 / 诊断规则
  ├── dayu-judge        判别器（rule / decision-model 两种后端）
  └── dayu-flow         流动 + 结算引擎
        └── dayu-core       门面：DayuCore 是唯一入口
              ├── dayu-mem-serve  HTTP + 前端
              ├── dayu-mem-cli    离线巩固工具（bin 名 dayu-mem）
              └── dayu-testkit  测试夹具
```

`test/corpus-gen` 与 `test/verification` 也在 workspace 里，但它们是
**可执行逻辑**不是库，见第 6 节。

---

## 5. 路径约定

一切路径以 **`install_root`** 为基准，不是 CWD。

```rust
// crates/dayu-config/src/paths.rs
pub fn install_root() -> PathBuf   // 从 current_exe() 向上找 config.toml
                                   // 或 config/default.toml，最多 8 层
pub fn resolve(p: &Path) -> PathBuf // 绝对路径原样返回，相对路径拼 install_root()
```

开发形态（仓库里）：`install_root` = 仓库根，因为根下有 `config/default.toml`。
发布形态（解压后）：`install_root` = 解压根目录，因为根下有 `config.toml`。

| 产物 | 位置 | 由谁创建 |
|:--|:--|:--|
| 日志 | `<install_root>/logs/dayu.YYYY-MM-DD.log` | `dayu_observability::init` |
| 指标 | `<install_root>/logs/metrics.YYYY-MM-DD.jsonl` | 同上 |
| 库目录 | `<install_root>/out/serve-store/` | `paths::default_store_dir()` |
| 默认库 | `<install_root>/out/serve-store/human_dayu_mem.tdb` | `paths::default_store_path()` |

**serve 与 cli 默认打开同一个库**。serve 是多 profile 的：
`db_path(profile)` = `store_dir.join(db_file_name(profile))`，
默认 profile 是 `human`；cli 的 `--store` 默认值就是
`paths::default_store_path()`。这两个函数与 `DEFAULT_PROFILE`、`db_file_name`
都定义在 `dayu-config/src/paths.rs`，**不允许在别处再写一份**——
曾经 serve 用 `out/serve-store`、cli 用 `out/dayu-store`，
用户跑完 `dayu merge` 在网页上什么变化都看不到。

`TriviumDB` **只建库文件不建父目录**，所以 `open_store` 开头会
`create_dir_all(parent)`。`dayu-mem-cli` 在算完 `store_path` 后也立刻建一次，
因为配置审计（`audit::check_and_record`）早于开库。

配置里的 `log_dir` / `db_path` 允许写相对路径，`paths::resolve` 负责解析。

---

## 6. 测试体系

```
test/verification/   可执行逻辑（分层：smoke / bench / eval / scenario / tools）
test/data/           数据资产（跨运行存活，可复用，删了要重算）
test/config/         配置（base.toml + profiles + scenarios 声明）
test/artifacts/      运行产物（每次运行一个自包含目录，整目录可删）
test/logs/           跨运行的日志汇总（只有长期库场景写这里）
```

`test/verification/src/paths.rs` 是这些位置的唯一来源，别在别处硬编码。

**两种 logs 的边界**只有一条判据：**日志的寿命等于它记录的库的寿命**。

| 库 | 日志 | 入口 |
|:--|:--|:--|
| `artifacts/<run>/db/`（每次新建） | `artifacts/<run>/logs/` | `Harness::init` |
| `data/longterm/main.tdb`（固定复用） | `test/logs/` | `Harness::init_longterm` |

新增场景一律用 `Harness::init`。

日志是**进程级**资源（`tracing_subscriber::init` 只能装一次），
`test/verification/src/logging.rs` 用 `OnceLock` 保证只装一次，
目录取**第一个调用者**传的。目录优先级：
`init_once(Some(&path))` 参数 > `DAYU_TEST_LOG_DIR` 环境变量 >
`test/artifacts/_logs/<stamp>/`。

---

## 7. 踩过的坑（改代码前必读）

### 7.1 `esaxx_fast` 与 `onig` 会炸链接

```
LNK2038: RuntimeLibrary 的值"MD_DynamicRelease"不匹配"MT_StaticRelease"
  (libesaxx_rs(esaxx.o) 中)
```

`tokenizers` 的 `esaxx_fast` 特性拉入 `esaxx-rs`，它的 build.rs 硬编码
`/MT`；`llama-cpp-sys-2` 默认 `/MD`。同一 exe 内 CRT 不能混用。

`dayu-chunk` 曾单独写 `features = ["onig"]`，与 workspace 的 `fancy-regex`
**合并**后又拉进 `onig_sys`（C 语言 oniguruma），同样 `/MT`。

现状：workspace 只留 `fancy-regex`，`dayu-chunk` 写 `tokenizers = { workspace = true }`。
**不要加回 `esaxx_fast` / `onig` / `default-features`。**

### 7.2 decoder 模型必须走 `decode()`，encoder 模型必须走 `encode()`

`ctx.encode()` 会构建 `LLM_GRAPH_TYPE_ENCODER` 图。Qwen3 是 decoder-only，
没实现这张图 → `process_ubatch` 拿到空图 → `sched_reserve` 解引用空指针 →
**无日志的 `STATUS_ACCESS_VIOLATION`**。

不能用 `llama_model_has_encoder()` 作判据：它只认 `T5` / `T5ENCODER` /
`EAGLE3` / `DFLASH`，BERT 不在白名单但 BERT 确实走 `encode`。

`gguf.rs` 用 `general.architecture` 元数据判定，名单在两处保持一致：
`GgufConfig::default()` 里的 `DEFAULT_ENCODE_ARCHS`（`gguf.rs:151`）与
`Config::embedding_gguf_encode_archs`（`config.rs:306`，`dayu-core` 会用它
覆盖前者）：

```
bert / nomic-bert / nomic-bert-moe / jina-bert-v2 /
xlm-roberta / distilbert / eurobert / eurobert2 / t5encoder
```

`should_encode(mode, arch, whitelist)`（`gguf.rs:126`）是纯函数，
`call_mode` 为 `auto` 时查表，为 `encode` / `decode` 时直接听配置。
两处调用点（`encode_single` / `encode_multi`）都走它。

### 7.3 `embedded-frontend` 不在默认特性里

```toml
# crates/dayu-mem-serve/Cargo.toml
default = ["http"]
```

不开这个特性，`api.rs` 会走 `ServeDir::new(dist)` 分支，从磁盘读
`web/dist`。发布包里没有这个目录，用户打开浏览器是 404。

`scripts/dist.ps1` / `dist.sh` 显式加 `--features embedded-frontend`。
开了之后 `crates/dayu-mem-serve/build.rs` 会自动把 `web/` 编成 wasm 并生成
`web/dist`——所以 **`web/dist` 是构建产物，不是源文件**。单独刷新用
`just web`。

### 7.4 前端构建依赖 `node_modules`

`build.rs` 第 3 步要拷
`node_modules/three/build/three.module.js`（three.js 是运行时动态 import 的）。
`node_modules` 不入库，两处都已加「缺失则 `npm install`」。
Windows 上 `Command::new("npm")` 不按 PATHEXT 找 `npm.cmd`，必须写全名。

### 7.5 日志必须显式 flush

`WorkerGuard` 只在 drop 时刷缓冲。测试把 guard 存在 `static` 里永不 drop，
所以 `ObservabilityGuard` 提供 `flush()`，`dayu-verification/src/main.rs`
退出前调一次。不调的话 `dayu.*.log` 会是 0 字节。

### 7.6 encoder 要求 `n_ubatch >= n_tokens`

```cpp
GGML_ASSERT(cparams.n_ubatch >= n_tokens && "encoder requires n_ubatch >= n_tokens");
```

超长输入必须在 tokenize 后 `truncate(MAX_UBATCH)`。

### 7.7 库路径只能有一个来源

`dayu-mem-cli` 的 `--store` 曾经是裸相对路径 `store.tdb`，后来又改成
`out/dayu-store`，两次都和 `dayu-mem-serve` 的 `out/serve-store/human_dayu_mem.tdb`
对不上。发布后用户跑 `dayu merge` 改的库网页上看不到。

现在四处定义全部收敛到 `dayu-config/src/paths.rs`：

```rust
pub const DEFAULT_PROFILE: &str = "human";
pub fn db_file_name(profile: &str) -> String   // {profile}_dayu_mem.tdb
pub fn default_store_dir() -> PathBuf          // out/serve-store
pub fn default_store_path() -> PathBuf         // out/serve-store/human_dayu_mem.tdb
```

`dayu-mem-serve/src/state.rs` 用 `pub use dayu_config::paths::DEFAULT_PROFILE`
与 `use dayu_config::paths::db_file_name`，`preset.rs` 用
`paths::default_store_dir()`，`dayu-mem-cli` 用 `paths::store_path_for(profile)`。

`dayu-mem-cli` 选库有两种方式，互斥：

```bash
dayu -p 小红 merge          # <安装根>/out/serve-store/小红_dayu_mem.tdb
dayu -s /tmp/x.tdb merge   # 显式路径，覆盖 --profile
```

`db_file_name` 用 Unicode-aware 的 `is_alphanumeric`：`小红`、`あい`、`Ж`
是合法文件名，不能抹成下划线——否则不同中文角色名会撞进同一个库。
空串回落 `DEFAULT_PROFILE`。

---

## 8. 发布

```bash
just dist        # CUDA
just dist-cpu    # CPU
```

产物：`dist/dayu-mem-v<版本>-win64-<backend>.zip`

```
dayu-mem-v0.1.0-win64-cuda/
  bin/dayu-mem.exe
  bin/dayu-mem-serve.exe
  config.toml               ← 由 config/default.toml 文本替换生成，保留注释
  models/README.md          ← 模型不入包，用户自备
  README.md
  LICENSE
```

`config.toml` 的替换规则在 `scripts/dist.ps1`：`embedding_backend` 改 `gguf`、
`embedding_gguf_path` 指向 `models/Qwen3-Embedding-0.6B-Q8_0.gguf`、
取消 `embedding_dim` 的注释。

模型文件（632 MB）**不进 git，不进发布包**。

---

## 9. 文档索引

`docs/` 下按主题编号，每个主题有 `NN-logNN-*.md` 形式的实验记录。

**`docs/README.md` 是文档索引与一致性约定**：哪些文档核对过、核对到哪个 commit、
哪些还没核对。改描述实现细节的段落后，在文件头加 `> 最后核对：<commit>（<日期>）`
——没核对过的文档不写这一行，不写就是「未核对」，比写假日期诚实。

| 编号 | 主题 |
|:--|:--|
| 01 / 02 | 概念确认条目表与逐条说明（**改行为前先查这里**） |
| 03 | 设计说明 |
| 04 | 技术方案 |
| 05 | 流动算法 |
| 06 | 相关性三通道（+ 4 篇 log：多向量实测、MaxSim、词面索引、LoCoMo） |
| 07 | 结算与注入 |
| 08 | 切分（+ 6 篇 log） |
| 09 | 判别器 |
| 10 | 建球与合并（+ 2 篇 log） |
| 11 | 存储 |
| 12 | 可观测性 |
| 13 | 嵌入后端（+ 1 篇 log） |
| 14 | 测试体系 |
| 15 | agent 侧插件嵌入方案 |
| 16 | 配置与调参 |
| 17 | 静态链接与 CRT |
| 任务与进度 | 阶段划分与历史 |
| Rust最佳实践文档 | 编码规范基线（Rust 1.99 / Edition 2024） |
| JS 最佳实践文档 | 编码规范基线（Node 24 LTS / TypeScript 5.8+） |

最后两份是规范参考，不参与编号序列——它们是外部基线，不是本项目自己的设计记录。

`PROGRESS.md`（仓库根）是 `dayu-mem-serve` 的阶段表（S0–S10）。

---

## 10. 提交

Git 是 Windows 版，中文 commit message 在命令行直接传会乱码。约定：

```bash
cat > .commit_msg.txt <<'EOF'
type(scope): 一句话

正文
EOF
git add -A && git commit -F .commit_msg.txt
```

`.commit_msg.txt` 已在 `.gitignore` 里。

`.gitignore` 覆盖的运行时产物：`target/`、`/out/`、`logs/`、`*.tdb`、
`*.tdb.*`、`/dist`、`web/dist`、`web/target`、`web/node_modules`、
`test/artifacts/`、`test/data/*`（例外见文件内注释）、`models/`、
`test/data/weights/`。

**`out/` 是整目录忽略的**——里面 `.config_snapshot.config_snapshot.json`
不带 `.tdb` 后缀，曾经绕过 `*.tdb.*` 规则被误提交。

---

## 11. 交互约定

- `dayu-mem-serve --preset`：`eval`（默认，端口 0、无锁、无前端）/
  `visual`（7788、单实例锁、嵌前端）/ `serve`（7788、单实例锁、无前端）。
- `dayu-mem-cli` 子命令：`summaries` / `abstractions` / `merge` / `split` /
  `archive` / `decay-pipes` / `diagnose` / `scenario` / `meta`（含 `adopt` /
  `show`）/ `reembed`。
- 选库两种方式，**二选一且互斥**：
  `-p, --profile <name>`（默认 `human`，与 serve 同一套概念）或
  `-s, --store <path>`（直接给文件路径，只在操作非标准位置的库时用）。
- 注意 `Commands` 的 doc comment 容易错位：`Reembed` 的文档很长（实现步骤、
  待定、输出格式），曾经被写到 `Meta` 头上，导致 `--help` 里 `meta` 显示
  「重建向量」而 `reembed` 没有描述。改 enum 时注意注释归属。
- 所有 HTTP 接口在 `crates/dayu-mem-serve/src/api/`（`mem.rs` / `admin.rs` /
  `graph.rs` / `dto.rs`），`/mem/*` 是记忆读写，`/admin/*` 是运维，
  `/graph/*` 是可视化数据。

---

## 12. AI 协作约定

### 12.1 上下文压缩阈值

**禁止在上下文占用低于 60% 且低于 600K token 时压缩上下文。**

两个阈值**二选一判定**，满足任一即允许压缩：

| 条件 | 含义 |
|:--|:--|
| 占用 ≥ 60% | 按当前模型的上下文窗口比例算 |
| 总量 ≥ 600K token | 按绝对量算，防止窗口很大时比例迟迟不到 60% |

压缩是有损的：工具输出被摘要替代后，行号、完整错误串、字段名这些细节就
没了，之后要么靠 `decompress` 找回来（多一次往返），要么靠猜（更糟）。
两个阈值都没到就是富余空间，压了只会降低后续判断的准确率。

只在满足上述任一条件、且当前步骤确实不再需要那段内容时才压缩。

### 12.2 不要"顺手"改无关代码

改动范围以用户指令为准。发现别处有问题，先说，等确认。本仓库的
`AGENTS.md` 第 7 节列了已知的坑，那些是**记录**不是**待办**。

### 12.3 事实优先于推测

写文档、改注释、回答"为什么这样设计"时，先 `grep` 确认符号名和文件路径。
本仓库的 `AGENTS.md` 初稿就把 `embedding_gguf_encode_archs` 写成了
`embedding_encode_archs`——凭印象写的名字不存在，读者照着找会白费时间。

### 12.4 临时产物一律落在 `target/`

**开发过程中产生的、可随时删除且无影响的临时文件，只能放在 `target/` 下。**

`target/` 已经被 `cargo clean` 和 `.gitignore` 覆盖，是天然的垃圾场。
散落在别处的东西——仓库根的 `_cmbuild.log`、`probe.py`、`dump.json`、
`test-output.txt`——会出现在 `git status` 里、被误提交、被后来的人当成
有用资产保留下来。

```bash
# 对
cargo build > target/_build.log 2>&1
python probe.py > target/probe.out

# 错
cargo build > _cmbuild.log 2>&1
```

Cargo 自己的 build script 产物本来就在 `target/{debug,release}/build/`，
不需要额外处理。

**这条规则不适用于运行时产物。** 它们是用户数据，有独立位置（第 5 节）：

| 类别 | 位置 | 删了会怎样 |
|:--|:--|:--|
| 临时调试产物 | `target/` | 无影响 |
| 库文件 | `<install_root>/out/serve-store/*.tdb` | 记忆全丢 |
| 日志 | `<install_root>/logs/` | 历史丢失 |
| 测试产物 | `test/artifacts/<run>/` | 该次运行记录丢失 |

`test/artifacts/` 虽然也是"可整目录删除"，但它的价值在于**事后对比**
（不同配置下的注入长度、召回耗时），不属于「临时调试产物」。
