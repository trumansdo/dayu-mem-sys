# 大禹水利记忆网络 (Dayu Memory System)

基于水利隐喻的 AI 长期记忆系统——以"水流—管道—水球"模型实现记忆的存储、流动、结算与注入。

## 模块架构

```
┌──────────────────────────────────────────────────────────────────┐
│                         dayu-core                                 │
│                   统一入口 · 生命周期管理                            │
│         DayuCore::new(config) → recall / archive / flow           │
└──────┬───────┬───────┬───────┬───────┬───────┬──────────────────┘
       │       │       │       │       │       │
       ▼       ▼       ▼       ▼       ▼       ▼
┌──────────┐ ┌──────────┐ ┌──────────┐ ┌──────────┐ ┌──────────┐
│dayu-flow │ │dayu-judge│ │dayu-embed│ │dayu-storage│ │dayu-obs  │
│ 流动引擎  │ │ 判别引擎  │ │ 嵌入引擎  │ │ 存储引擎  │ │ 可观测性  │
│          │ │          │ │          │ │          │ │          │
│FlowEngine│ │JudgeEngi│ │Embedding │ │TriviumStore│ │MetricsRec│
│SettleEngi│ │MockJudge │ │MockEmbed │ │TriviumStorage│ │MockMetri│
│LossModel │ │OrtJudge │ │FixedEmbed│ │          │ │Diagnostic│
│          │ │          │ │OrtEmbed  │ │          │ │          │
└────┬─────┘ └────┬─────┘ └────┬─────┘ └────┬─────┘ └────┬─────┘
     │            │            │            │            │
     └────────────┴────────────┴────────────┴────────────┘
                            │
                            ▼
                    ┌──────────────┐
                    │ dayu-domain  │
                    │  领域类型层   │
                    │              │
                    │ Ball · Pipe  │
                    │ FlowEngine   │
                    │ StorageBack  │
                    │ JudgeBackend │
                    │ EmbeddingBa  │
                    │ MetricsRec   │
                    │ Config       │
                    └──────┬───────┘
                           │
                           ▼
                    ┌──────────────┐
                    │ dayu-config  │
                    │  配置系统     │
                    │              │
                    │ TOML 解析    │
                    │ arc-swap     │
                    │ 热更新       │
                    │ 校验         │
                    └──────────────┘
```

## 依赖方向（单向，零循环）

```
dayu-domain       ← 零依赖（纯 trait + newtype）
    ↑
dayu-config       ← dayu-domain
    ↑
dayu-flow         ← dayu-domain + dayu-config
dayu-judge        ← dayu-domain + dayu-config
dayu-embedding    ← dayu-domain + dayu-config
dayu-storage      ← dayu-domain
dayu-observability← dayu-domain
    ↑
dayu-core         ← 聚合以上全部 + dayu-testkit(dev)
    ↑
dayu-chunk        ← dayu-domain（切分在归档编排层调用）
dayu-lexical      ← dayu-domain（BM25 + jieba）
dayu-mem-cli      ← dayu-core
dayu-mem-serve    ← dayu-core + dayu-chunk + dayu-lexical
```

## 数据流

```
用户消息 ──→ DayuCore.recall()
                │
                ├──→ EmbeddingBackend.encode(text) → 嵌入向量
                ├──→ StorageBackend.query(embedding) → 候选球
                ├──→ FlowEngine.flow(store, query) → 点亮球列表
                ├──→ JudgeEngine.judge(lit_balls) → 注入块
                └──→ 返回 InjectionBlock[]

用户消息 ──→ DayuCore.archive_turn()
                │
                ├──→ EmbeddingBackend.encode(text)
                ├──→ StorageBackend.insert(ball)
                ├──→ FlowEngine.flow(store, query) → 点亮
                ├──→ SettleEngine.settle(lit_balls) → 强化/衰减/新建
                └──→ StorageBackend.commit()
```

## 目录结构

```
dayu-mem-sys/
├── crates/
│   ├── dayu-domain/       # 领域类型：trait + newtype + 错误
│   │   └── src/
│   │       ├── types/     # BallId, PipeId, ContentId, TurnId, Config, LossRate
│   │       ├── error.rs   # DomainError, FlowError, StorageError, ValueError
│   │       ├── traits.rs  # FlowEngine, StorageBackend, JudgeBackend, EmbeddingBackend
│   │       └── lib.rs
│   ├── dayu-config/       # 配置系统：TOML + arc-swap + 热更新 + 校验
│   ├── dayu-flow/         # 流动引擎 + 结算引擎 + 损失模型
│   │   └── src/
│   │       ├── engine.rs  # FlowEngine: 逐跳流动，先扣损再判断
│   │       ├── settle.rs  # SettleEngine: 结算 + 路径折扣 + 注入渲染
│   │       ├── loss.rs    # LossModel trait + PipeWeightLossModel + ConstantLossModel
│   │       └── lib.rs
│   ├── dayu-judge/        # 判别引擎：Mock + ONNX 后端
│   │   └── src/
│   │       ├── mock.rs    # MockJudgeBackend
│   │       ├── ort.rs     # OrtJudgeBackend (feature=onnx)
│   │       └── lib.rs
│   ├── dayu-embedding/    # 嵌入引擎：Mock + Fixed + ONNX 后端
│   │   └── src/
│   │       ├── mock.rs    # MockEmbeddingBackend
│   │       ├── fixed.rs   # FixedEmbeddingBackend
│   │       ├── ort.rs     # OrtEmbeddingBackend (feature=onnx)
│   │       └── lib.rs
│   ├── dayu-storage/      # 存储引擎：Memory + Trivium(JSON文件)
│   │   └── src/
│   │       ├── trivium.rs # TriviumStorage (TriviumDB 0.9.0)
│   │       ├── trivium.rs # TriviumStorage (JSON文件过渡方案)
│   │       └── lib.rs
│   ├── dayu-observability/# 可观测性：MetricsRecorder + Mock + 诊断规则
│   │   └── src/
│   │       ├── mock.rs    # MockMetricsRecorder
│   │       └── lib.rs
│   ├── dayu-core/         # 统一入口：建球/合并/纠正/编排 + 维度校验
│   ├── dayu-chunk/        # 文本切分：五层切分 + 碎片判据 + 文体检测
│   ├── dayu-lexical/      # 词面索引：BM25 + jieba + 词典版本
│   ├── dayu-mem-cli/      # CLI 工具：命令行交互
│   ├── dayu-mem-serve/    # HTTP 服务 + 单文件嵌入前端（build.rs 自动构建）
│   └── dayu-testkit/      # 测试夹具：共享测试工具
├── web/                   # 可视化前端（独立 workspace，只编到 wasm32）
│   ├── src/               # Leptos CSR 组件（app.rs / scene.rs / api.rs）
│   ├── js/                # Three.js 渲染层（scene.js / pure.js / dispose.js）
│   ├── test/              # node:test 纯函数单测
│   ├── build.sh           # 手工构建入口（日常用 cargo build 即可）
│   └── dist/              # 构建产物，git 忽略，由 build.rs 自动生成
├── agent-extensions/      # 宿主适配层（各宿主的薄翻译层）
│   ├── dayu-dsh-plugin/   # dsh 插件
│   │   ├── src/           # index / client / queue / digest / types / remember
│   │   ├── tests/         # node:test，不需要 dsh 运行时
│   │   ├── bin/           # replay.mjs / compare.mjs / report.mjs
│   │   └── docs/          # 设计说明（dsh 版本基线与破坏性变更）
│   └── pi-agent/          # pi-agent 扩展
│       └── src/           # before_agent_start / turn_end / session_before_compact
├── models/                # 模型文件（junction → <models_dir>）
├── scripts/               # 工具脚本
│   └── download_embedding_model.ps1
├── docs/                  # 设计文档
│   ├── 00-对话.md
│   ├── 01-概念确认条目表.md
│   ├── 02-概念确认条目说明.md
│   ├── 03-大禹水利记忆系统-设计说明文档.md
│   ├── 04-技术方案.md      # 选型 + 标准 + 按运行时序的技术说明
│   ├── 05-实施规划文档.md
│   ├── 06-测试方案原则.md
│   ├── 07-设计图uml图集.md
│   └── …                  # 08–19 见 docs/ 目录
├── PROGRESS.md            # 实施进度追踪
├── Cargo.toml             # workspace 根配置
└── README.md
```

## 核心概念

| 概念 | 隐喻 | 对应 |
|:--|:--|:--|
| **水球 (Ball)** | 记忆单元 | 一条对话片段、一个知识点 |
| **管道 (Pipe)** | 记忆关联 | 两个水球之间的语义连接 |
| **水流 (Flow)** | 记忆检索 | 从查询出发，沿管道逐跳流动 |
| **点亮 (Lit)** | 记忆命中 | 水流经过的水球被"点亮" |
| **结算 (Settle)** | 记忆巩固 | 强化有效路径，衰减无效路径 |
| **注入 (Inject)** | 记忆呈现 | 将点亮的水球注入 AI 上下文 |
| **损失 (Loss)** | 记忆衰减 | 管道双重角色：阻力 + 损耗 |

## 占位符约定

本文档及 `docs/` 下的文档不写入具体机器上的绝对路径，统一用下表占位符。
看到占位符时，替换成本机实际路径即可。

| 占位符 | 含义 |
|:--|:--|
| `<repo_dir>` | 本仓库根目录 |
| `<code_dir>` | 代码总目录 |
| `<cargo_home>` | `CARGO_HOME`，Cargo 注册表与工具链缓存 |
| `<target_dir>` | `CARGO_TARGET_DIR`，**建议放在短路径**（Windows `MAX_PATH` 限制） |
| `<dev_dir>` | 开发工具安装根目录 |
| `<miniforge_dir>` | Miniforge / conda 安装目录（提供 `ninja.exe`） |
| `<cygwin_dir>` | Cygwin 安装目录 |
| `<tmp_dir>` | 临时目录 |
| `<home_dir>` | 用户主目录 |
| `<dsh_dir>` | dsh（DeepSeek Harness）配置目录 |
| `<models_dir>` | 模型文件根目录（LM Studio 或 HuggingFace，二选一） |
| `<hf_cache_dir>` | HuggingFace 缓存目录（`HF_HOME`，仅下载时用） |
| `<locomo_dir>` | LoCoMo 基准数据目录 |
| `<eval_dir>` | `memory-core-eval` 评测工具仓库 |

路径分隔符统一用 `/`。`C:\Program Files\...` 这类系统与第三方软件的**标准安装路径**保留原样。

## 开发环境

| 项 | 值 |
|:--|:--|
| `CARGO_HOME` | `<cargo_home>` |
| `CARGO_TARGET_DIR` | `<target_dir>` —— **必须**。默认 target 路径超 Windows `MAX_PATH`，`c1xx` 会直接失败 |
| 构建入口 | **`just <task>`**。每个任务都经 `_cargo` 私有配方，它负责 source `scripts/env.ps1`（设 `CARGO_HOME` / `CARGO_TARGET_DIR` / MSVC 环境）。**不要直调 `cargo`** —— 环境变量不在，会掉进默认 target 路径 |
| 任务列表 | `just --list`。常用：`check` / `check-ws` / `test` / `test-ws` / `clippy` / `build` / `example` / `eval` / `locomo-starts` / `diag` / `serve` / `serve-gguf` / `dist` |
| C++ 工具链（仅 GGUF 需要） | VS 2022 Build Tools，路径 `D:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools`，必须用 `vcvars64.bat -vcvars_ver=14.40` |
| 内存（仅 GGUF 编译） | 提交余量 ≥ 5 GB。低于 5 GB 会 `C1060`，不是编译器堆上限问题 |

### 模型与数据

`<models_dir>` 是**模型文件根目录**，两种来源二选一：

| 来源 | `<models_dir>` 指向 | 获取方式 |
|:--|:--|:--|
| LM Studio | LM Studio 的模型目录 | GUI 搜索下载，自动分目录 |
| HuggingFace | 任意自选目录 | `huggingface-cli download` 或 `hf download` |

两者只是布局不同，本仓库不依赖具体哪个——配置文件里填完整路径即可。
用 LM Studio 时路径形如 `<models_dir>/<作者>/<仓库名>/<文件>.gguf`；
用 HF 时 `snapshot_download` 会额外套一层 `models--<作者>--<仓库名>/snapshots/<commit>/`。

| 项 | 路径 |
|:--|:--|
| 嵌入模型（bge-m3） | `<models_dir>/gpustack/bge-m3-GGUF/bge-m3-FP16.gguf` |
| Reranker | `<models_dir>/ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF/qwen3-reranker-0.6b-q8_0.gguf` |
| 决策模型（Jev） | `<models_dir>/chaoliangUNSW/Jev-Style-0.8B-Decision-v3-GGUF` |
| LoCoMo 基准数据 | `<locomo_dir>/data/locomo10.json` |

上表的子路径以 LM Studio 的布局为例。用 HF 下载时把 `gpustack/bge-m3-GGUF` 这类
「作者/仓库名」换成 HF 的 `models--作者--仓库名/snapshots/<commit>` 即可。

### 网络

GitHub 代理：`https://gh-proxy.org/https://github.com/...`。

- `ghproxy.net` 返回 403，不可用
- `api.github.com` 可直连，但仓库改名时返回 `Moved Permanently`

## 快速开始

### 装预编译包（推荐，零编译）

一条命令，自动选 CUDA / CPU 版、下载、解压、拉模型：

```powershell
irm https://github.com/trumansdo/dayu-mem-sys/releases/latest/download/install.ps1 | iex
```

默认装到 `D:\Program Files\dayu-mem`（需要管理员权限）。改位置：

```powershell
& ([scriptblock]::Create((irm https://github.com/trumansdo/dayu-mem-sys/releases/latest/download/install.ps1))) -InstallDir 'D:\apps\dayu'
```

装完直接跑：

```powershell
D:\Program Files\dayu-mem\bin\dayu-mem-serve.exe
# → http://127.0.0.1:7788
```

模型（约 640 MB）从 `hf-mirror.com` 下载，解压到安装目录的 `models/` 下。
已有模型时会跳过，`-SkipModel` 可强制跳过。

脚本参数：

| 参数 | 默认 | 说明 |
|:--|:--|:--|
| `-InstallDir` | `D:\Program Files\dayu-mem` | 安装根目录 |
| `-Backend` | `auto` | `cuda` / `cpu` / `auto`（探测 `nvidia-smi`） |
| `-Version` | 最新 | 如 `v0.1.0` |
| `-SkipModel` | — | 跳过模型下载 |
| `-ModelBaseUrl` | `https://hf-mirror.com` | 模型源 |

**不想跑脚本**：从 [Releases](https://github.com/trumansdo/dayu-mem-sys/releases) 下载
`dayu-mem-v*-win64-cuda.zip` 或 `-cpu.zip`，解压后把模型放进 `models/`。
包里的 `models/README.md` 写了具体步骤。

### 从源码编译

默认嵌入后端是**进程内 GGUF + CUDA**（`gguf-cuda`，即 `dayu-mem-serve` 的默认 feature）。
发布包用的就是这个：一次编译，之后不依赖任何外部服务。

```bash
just serve                              # 编 gguf-cuda + embedded-frontend
./target/release/dayu-mem-serve.exe     # → http://127.0.0.1:7788
```

不带 `--preset` 时默认走 `visual`（固定 7788 端口、单实例锁、嵌入前端）。

**首次编译 10–20 分钟**（拉 llama.cpp + 编 CUDA），之后增量编译秒级。
以下三种情况可以换后端：

| 场景 | 换什么 | 编译参数 |
|:--|:--|:--|
| 没有 NVIDIA GPU | 纯 CPU GGUF | `--no-default-features --features gguf` |
| 不想装 C++ 工具链 | HTTP（连 LM Studio / Ollama） | `--no-default-features --features http` |
| 已有 ONNX 模型 | ONNX | `--no-default-features --features onnx` |

三种替代方式详述如下，按「省事 → 折腾」排列。

### 备选一：HTTP（零 C++ 编译，最省事）

嵌入走外部 HTTP 服务，`cargo build` 不需要任何 C++ 工具链。

```bash
# 1. 起一个 OpenAI 兼容的嵌入服务（LM Studio / Ollama / SiliconFlow 均可）
#    LM Studio：下载 bge-m3，打开 Local Server（默认 http://127.0.0.1:1234/v1）

# 2. 编译（必须显式关掉默认的 gguf-cuda）
cargo build -p dayu-mem-serve --release --no-default-features --features http

# 3. 配置端点：config.toml 里 embedding_backend = "http"，
#    embedding_api_base / embedding_api_model 指向上面的服务

# 4. 启动
./target/release/dayu-mem-serve.exe --store-dir ./data
```

**耗时**：首次编译约 3–5 分钟（纯 Rust，无 C++）。

### 备选二：ONNX（下载运行时，无需编译器）

进程内推理，`ort` crate 在构建时自动下载 onnxruntime。

```bash
cargo build -p dayu-mem-serve --release --no-default-features --features onnx
```

需要准备 ONNX 格式的模型文件（`model.onnx` + `tokenizer.json`），在 `config.toml` 的 `embedding_model_path` / `embedding_tokenizer_path` 里指向。

**耗时**：首次编译约 4–6 分钟（含 onnxruntime 下载）。

### 默认方式：GGUF（进程内，需 C++ 工具链）

`llama-cpp-2` 会 vendored 编译 llama.cpp（约 130 个 C++ 文件）。**这是三种方式里唯一需要 C++ 编译器的**，也是默认方式。

#### 前置：Visual Studio Build Tools

Windows 上**只能用 MSVC**。

1. 下载 [Build Tools for Visual Studio 2022](https://visualstudio.microsoft.com/downloads/#build-tools-for-visual-studio-2022)
2. 勾选 **「使用 C++ 的桌面开发」**
3. 在「单个组件」里**额外勾选「C++ Clang tools for Windows」**（提供 `libclang.dll`，`bindgen` 需要）
4. 体积约 **2–4 GB**

确认三个文件存在：

```
C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat
C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.40.*\bin\Hostx64\x64\cl.exe
C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\Llvm\x64\bin\libclang.dll
```

#### 编译

**必须在 `cmd` 或 PowerShell 里。git-bash / cygwin / MSYS2 会失败。**

```bat
@echo off
chcp 65001 >nul

call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" -vcvars_ver=14.40

set CMAKE_UNITY_BUILD=OFF
set CMAKE_BUILD_PARALLEL_LEVEL=4

cargo build -p dayu-mem-serve --release --no-default-features --features gguf
```

纯 CPU 版要显式 `--no-default-features`——默认的 `gguf-cuda` 会多编一层 CUDA 内核。
CUDA 版直接 `just serve`（或 `cargo build -p dayu-mem-serve --release`）。

**耗时**：配置正确时约 **1.5 分钟**（CPU 版）；CUDA 版再加 5–15 分钟；配置错误会反复失败（见下）。

#### 三个设置项，缺一失败

| 设置 | 不加的后果 |
|:--|:--|
| `-vcvars_ver=14.40` | `vcvars64.bat` 默认选 14.32.31326 → `src/llama-arch.cpp` 报 `C1060: 编译器的堆空间不足` |
| `CMAKE_UNITY_BUILD=OFF` | llama.cpp 默认把几十个 `.cpp` 合成一个 `unity_N_cxx.cxx` → 单编译单元过大 → `C1060` |
| `CMAKE_BUILD_PARALLEL_LEVEL=4` | 默认取逻辑核数（如 20）→ 并发 `cl.exe` 打爆提交内存 → `MSB6003` / `OutOfMemoryException` |

#### 内存是硬约束

`cl.exe` 单进程峰值约 **300 MB**，但并发和 MSBuild 会推高提交内存。

```powershell
$os = Get-CimInstance Win32_OperatingSystem
"提交可用: {0:N1} GB / 上限: {1:N1} GB" -f ($os.FreeVirtualMemory/1MB), ($os.TotalVirtualMemorySize/1MB)
```

低于 5 GB 就加大页面文件（比关程序可靠）。

#### 加大提交内存（Windows）

`CommitLimit = 物理内存 + 页面文件`。默认页面文件往往只有几 GB，提交上限被卡住。

**第一步：解除「页文件必须在系统盘」限制**

```powershell
$key = "HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management"
# 这个值为 1 时，启动时只认系统盘，其它盘的配置被静默忽略
New-ItemProperty -Path $key -Name "PagefileOnOsVolume" -PropertyType DWord -Value 0 -Force
New-ItemProperty -Path $key -Name "TemporaryPageFile" -PropertyType DWord -Value 0 -Force
```

**第二步：配置页面文件**

```powershell
Set-ItemProperty -Path $key -Name "PagingFiles" `
                 -Value @("C:\pagefile.sys 2048 2048","E:\pagefile.sys 32768 32768") -Type MultiString
```

`C:` 保留 2 GB 作崩溃转储锚点，大页文件放独立 SSD。**重启生效**。

**第三步（可选）：立即创建，不重启**

```powershell
wmic pagefileset where name="E:\\pagefile.sys" delete
wmic pagefileset create name="E:\\pagefile.sys",InitialSize=32768,MaximumSize=32768
```

> 直接改注册表 `PagingFiles` 不会立即创建文件。WMI 的 `Delete`/`Create` 才会。

**验证**：

```powershell
Get-CimInstance Win32_PageFileUsage | Select Name, AllocatedBaseSize
$os = Get-CimInstance Win32_OperatingSystem
"提交上限: {0:N1} GB" -f ($os.TotalVirtualMemorySize/1MB)
```

#### CUDA 加速

```bash
# 前提：已装 CUDA Toolkit，且 nvcc 在 PATH
set CMAKE_UNITY_BUILD=OFF
set CMAKE_BUILD_PARALLEL_LEVEL=4
cargo build -p dayu-mem-serve --release --no-default-features --features gguf-cuda
```

`gguf-cuda` 用 `llama-cpp-2/cuda-no-vmm`——**VMM 模式在 Windows 上会顶到提交上限**，必须关掉。

实测 RTX 3070：**13000+ tok/s**，CPU 只有 150 tok/s。

### 三方式对比

| 方式 | 默认 | 需 C++ 编译器 | 需下载模型 | 首次编译 | 适合 |
|:--|:--:|:--|:--|:--|:--|
| GGUF-CUDA | ✅ | ✅ MSVC + cmake + CUDA | `.gguf` | 10–20 min | 有 GPU、要单文件部署 |
| GGUF（CPU） | | ✅ MSVC + cmake | `.gguf` | 1.5 min（配置正确） | 无 GPU |
| ONNX | | ❌ | `.onnx` + `tokenizer.json` | 4–6 min | 单机、不想起外部进程 |
| HTTP | | ❌ | LM Studio 拉模型 | 3–5 min | 无 GPU、多机共享、**先跑通** |

「默认」列指不带 `--no-default-features` 时编哪个。`just test-ws` 走 `test-support`
（确定性假后端），不编 llama.cpp，秒级。

### 其它常用任务

```bash
just test-ws            # 全工作区测试（701 个，走 test-support，不编译 llama.cpp）
just clippy             # 静态检查
just example            # 跑 gguf_demo —— 注意：这个会编译 llama.cpp
./scripts/download_embedding_model.ps1   # 下载 bge-m3
```

`just check` / `test` / `build` / `example` / `eval` / `locomo-starts` / `diag` / `serve` 这些任务**都强制 `--features gguf`**，所以都会触发 C++ 编译。只想跑测试的话用 `test-ws`。

> 每个任务都经 `_cargo` 私有配方，它负责 source `scripts/env.ps1`（设 `CARGO_TARGET_DIR` 等）。**不要直调 `cargo`**，否则环境变量不在，会掉进默认 `target/`。

## 常见问题（嵌入后端）

### `C1060: 编译器的堆空间不足`

**先查内存余量**，不要先怀疑编译器堆上限。`cl.exe` 峰值只有 300 MB 就报这个错，说明是**虚拟地址预留失败**。

```powershell
(Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory / 1MB
```

低于 5 GB 就关程序或加页面文件。

### `C1356: 无法找到 mspdbcore.dll`

不要改 VS 安装目录下的 `Microsoft.VCToolsVersion.*.props`。正确做法是用 `-vcvars_ver=14.40` 参数，让 `PATH` 和 `VCToolsVersion` 一起切。

### `clang++.exe: No such file or directory`

在 git-bash / cygwin 里直接跑 `cargo build` 会导致。改用 `cmd` 或 PowerShell。

### `CMAKE_GENERATOR_TOOLSET does not match the toolset used previously`

`llama-cpp-sys-2` 的 `build.rs` 硬编码了 `-Thost=x64`。不要从外部设 `CMAKE_GENERATOR_TOOLSET`。删掉缓存重来：

```bash
rm -rf "$CARGO_TARGET_DIR"/release/build/llama-cpp-sys-2-*
```

### Windows 上为什么不能用 MinGW / cygwin / MSYS2

| 原因 | 说明 |
|:--|:--|
| `bindgen` 需要 `libclang.dll` | MinGW 不自带。补的话要下 1 GB 的 LLVM Windows release |
| CUDA 的 `nvcc` 只认 MSVC | 要保留 CUDA 就必须用 `cl.exe` 作 host compiler |
| cygwin 的 POSIX 路径层 | cmake 处理 `D:/a/b` 这类 Windows 路径会出错 |
| 全局 `rustflags` 污染 | 若 `~/.cargo/config.toml` 有 `-C linker=rust-lld.exe`，在 bash 里会让 cmake 探测到 `clang++.exe` |

### 为什么不能直接用 llama.cpp 的预编译 DLL

llama.cpp 官方 release 只提供 **exe + dll**，没有 `.lib` 导入库、没有头文件、没有 CMake config。`llama-cpp-sys-2` 的设计是**编译 vendored 源码**，没有「链接外部二进制」的模式。

## 可视化前端

`dayu-mem-serve` 带一个 Three.js 星图界面，默认编进二进制——**运行时不依赖任何外部文件**。

```bash
# 一条命令：自动构建前端（wasm + 静态资源）并嵌入 exe
cargo build -p dayu-mem-serve --release --features embedded-frontend

# 启动可视化模式（固定端口 7788）
./target/release/dayu-mem-serve.exe --preset visual --store-dir ./data
```

### 构建链路

```
crates/dayu-mem-serve/build.rs
  ├─ mtime 判断：前端源比 web/dist 新才重建（未变时 0.35s 跳过）
  ├─ [1/3] cargo build -p dayu-web --target wasm32-unknown-unknown --release
  ├─ [2/3] wasm-bindgen --target web
  └─ [3/3] 拷 index.html / styles.css / three.module.js / js/
        ↓
  rust-embed 编译期嵌入 → exe 自带全部前端
```

**`web/dist` 是构建产物**：已在 `.gitignore` 中排除，新克隆仓库时不存在，首次 `cargo build --features embedded-frontend` 会自动生成。

需要强制刷新时用 `just web`——它就是带 `embedded-frontend` 编一次后端，
让 `build.rs` 自己比对 mtime；前端源没改时是空操作。

构建逻辑**只有 `build.rs` 一份实现**。不做「只编前端、不碰后端」的独立脚本：
`build.rs` 用 Rust 写全三步是因为 Windows 上裸 `bash` 会解析到 WSL 的 bash，
而 WSL 访问不了 `D:\`。两份实现的同步成本大于每次多编一个 crate 的增量开销。

### 运行模式

| 预设 | 端口 | 前端 | 用途 |
|:--|:--|:--|:--|
| `eval`（默认） | 内核分配 | 不提供 | 评测：无单实例锁，可并行 |
| `visual` | 7788 固定 | **嵌入** | 可视化：单实例锁 |
| `serve` | 7788 固定 | 不提供 | 长期服务 |

## 测试覆盖

**701 个测试**，覆盖全部 13 个 crate（`grep -rh '#\[test\]\|#\[tokio::test\]'` 统计）：

| Crate | 测试数 | 覆盖内容 |
|:--|--:|:--|
| dayu-chunk | 140 | 五层切分、碎片判据、文体检测、语料校验 |
| dayu-core | 106 | 建球、合并、纠正、编排、端到端 |
| dayu-flow | 103 | 流动引擎、结算引擎、损失模型、注入排序 |
| dayu-mem-serve | 75 | HTTP 端点、API 契约、词面隔离 |
| dayu-domain | 58 | newtype、Config、错误、实体不变量 |
| dayu-storage | 52 | StorageBackend 契约、TriviumDB 映射、编码 |
| dayu-config | 51 | TOML 解析、五源合并、热更新、校验、审计 |
| dayu-embedding | 39 | 四后端（ort / gguf / http / test）、降级 |
| dayu-lexical | 34 | BM25、jieba、词典版本、持久化 |
| dayu-judge | 22 | 三后端（rule / embedding / decision_model） |
| dayu-observability | 12 | 指标记录、诊断规则 |
| dayu-mem-cli | 6 | 子命令、配置加载 |
| dayu-testkit | 3 | 共享测试夹具 |

**默认 `just test` 必须秒级**：`dayu-flow` 的 dev-deps 不含 TriviumDB / ONNX，真实依赖只在 `--features` 或集成测试里。详见 `docs/14-测试体系.md`。
