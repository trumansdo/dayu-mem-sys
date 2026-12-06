# 17 · 静态链接与 CRT

> 目标：`dayu-mem-serve.exe` / `dayu-mem.exe` 拷到一台没装 Visual C++ 运行库的 Windows 上能直接跑。
>
> 状态：**技术已验证可行，但当前未采用**（2026-12-03）。
>
> - 静态 CRT 本身完全跑通：`vcruntime140.dll` / `msvcp140.dll` 已从依赖中消失，`cargo test -p dayu-verification --lib --no-run` 链接成功，LNK2038 消失。
> - 但即使 CRT 静态化，产物仍依赖 `VCOMP140.DLL`、`cudart64_12.dll`、`cublas64_12.dll`（§7）。要真正单文件，还得继续改。
> - **权衡结论**：目标用户基本都有开发环境，为了少装一个 VC++ Redistributable 而承担「依赖库编译选项与上游不一致」的长期维护成本，不划算。**保持默认的 `/MD`。**
>
> 本文档保留完整做法与验证数据，需要时照着重开即可。重开只需改两处：
>
> 1. `.cargo/config.toml` 的 `[build] rustflags` 加 `"-C", "target-feature=+crt-static"`
> 2. `.cargo/config.toml` 加 `[env]` 段，内容见 §4.5
> 3. 删掉 `target/release/build/llama-cpp-sys-2-*` 与 `.fingerprint/llama-cpp-sys-2-*` 重编
>
> **不需要改任何第三方 crate 的源码**——§4.5 的环境变量方案已实测通过。

---

## 1. 为什么要静态 CRT

MSVC 有两种 C 运行库：

| 选项 | 含义 | 产物依赖 |
|:--|:--|:--|
| `/MD`（默认） | 动态链接 CRT | `vcruntime140.dll` + `msvcp140.dll` + `ucrtbase.dll` |
| `/MT` | 静态链接 CRT | 无 |

`/MD` 的产物在没装 VC++ Redistributable 的机器上启动就报：

```
由于找不到 VCRUNTIME140.dll，无法继续执行代码。
```

Windows 10/11 一般自带 UCRT，但**不保证**带 `vcruntime140`（那是 VC++ 2015-2022 Redistributable 装的）。分发一个单文件 exe 时这是硬约束。

静态 CRT 的代价：每个 exe 大 200-400 KB，且**不能跨模块共享 CRT 状态**（各自独立的堆、`errno`、`FILE*` 表）。对单 exe 工具没有影响。

---

## 2. 三个必须同时改的地方

CRT 是**链接期属性**，但这里有三个独立的编译单元，各有各的开关：

```
┌─────────────────────────────────────────────┐
│  dayu-mem-serve.exe                             │
│  ├── Rust 代码          → rustc 的 +crt-static │
│  ├── llama.cpp (C/C++)  → CMake 的 CMAKE_MSVC_RUNTIME_LIBRARY │
│  └── ggml-cuda (CUDA)   → CMake 的 CMAKE_CUDA_FLAGS_RELEASE  │
└─────────────────────────────────────────────┘
```

**三者必须一致**。混用 `/MT` 和 `/MD` 会在链接期报：

```
LNK2038: 检测到“RuntimeLibrary”的不匹配项: 值“MT_StaticRelease”不匹配值“MD_DynamicRelease”
```

而且不是报一个，是报几十个（每个 .obj 一次）。

---

## 3. Rust 侧

`.cargo/config.toml`：

```toml
[build]
rustflags = [
    "-C", "target-cpu=x86-64-v3",
    "-C", "linker=link.exe",
    "-C", "target-feature=+crt-static",
]
```

`+crt-static` 让 rustc 给所有 Rust crate 传 `/MT`。这一条**只影响 Rust**，不影响 C/C++ 依赖。

改完必须**全量重编**——CRT 选择变了，所有 crate 的 ABI 都变。`cargo clean` 或删 `target/release/{.fingerprint,deps,build}`。

---

## 4. llama.cpp 侧：`config.static_crt()` 是 no-op

### 4.1 表象

设 `LLAMA_STATIC_CRT=1` 后重编，`CMakeCache.txt` 里：

```cmake
CMAKE_C_FLAGS_RELEASE:STRING= /O2 /DNDEBUG /Ob2 -nologo -MT -Brepro -W0
CMAKE_CXX_FLAGS_RELEASE:STRING= /O2 /DNDEBUG /Ob2 -nologo -MT -Brepro -W0
```

`-MT` 在。但 `build.ninja` 里的实际命令行：

```
FLAGS = /O2 /DNDEBUG /Ob2 -nologo -MT -Brepro -W0 /O2 /Ob2 /DNDEBUG -std:c11 -MD /utf-8 ...
```

**`-MT` 后面又跟了个 `-MD`**。MSVC 取最后一个，所以实际是动态 CRT。

### 4.2 根因

`cmake-0.1.58/src/lib.rs:541`：

```rust
if let Some(static_crt) = self.static_crt {
    c_cfg.static_crt(static_crt);
    cxx_cfg.static_crt(static_crt);
}
```

它把 flag 转发给**内部的 `cc::Build`**——那是给「cmake-rs 自己调 cc 编东西」用的。而 llama.cpp 走的是 CMake，`cc::Build` 从头到尾没参与。

`config.static_crt(true)` 唯一的实际效果是往 `CMAKE_C_FLAGS_RELEASE` 追加一个 `-MT`。但 CMake 生成构建文件时，会按 `CMAKE_MSVC_RUNTIME_LIBRARY` 的默认值（`MultiThreadedDLL`）**再追加一次 `-MD`**，位置在后，覆盖前者。

`CMAKE_MSVC_RUNTIME_LIBRARY` 在 CMakeCache 里压根不存在——说明 cmake-rs 从来没设过它。

### 4.3 CUDA 侧另有一个坑

即使 C/C++ 修好了，`ggml-cuda` 的 `.cu` 文件仍走 `CMAKE_CUDA_FLAGS_RELEASE`：

```cmake
CMAKE_CUDA_FLAGS_RELEASE:STRING=-Xcompiler="-O2 -Ob2" -DNDEBUG
```

**没有任何 `/MT`**。CUDA 的 flag 变量和 C/C++ 完全独立，改 `CMAKE_C_FLAGS_RELEASE` 影响不到它。

### 4.4 试过但失败的路子

| 尝试 | 结果 |
|:--|:--|
| `NVCC_PREPEND_FLAGS="-Xcompiler /MT"` | 按空格拆成 `-Xcompiler` 和 `/MT` 两个参数，nvcc 报 `Unknown option '/MT'` |
| `NVCC_PREPEND_FLAGS="-Xcompiler=/MT"` | CUDA compiler check 阶段失败 |
| 只改 `CMAKE_MSVC_RUNTIME_LIBRARY`（不动 CUDA） | C/C++ 变 `/MT`，CUDA 仍 `/MD`，链接报 55 个 `__imp__wgetenv` / `__imp__putenv_s` / `__imp__ldsign` 未解析 |
| MSBuild generator 重编 | 撞 `MSB4175`（见 §5） |

### 4.5 实际方案：环境变量（不需要改源码）

`llama-cpp-sys-2-0.1.161/build.rs` 第 772-777 行有一段：

```rust
// Pass CMAKE_ environment variables down to CMake
for (key, value) in env::vars() {
    if key.starts_with("CMAKE_") {
        config.define(&key, &value);
    }
}
```

**它把所有 `CMAKE_` 开头的环境变量原样转成 `-DCMAKE_XXX=value`。** 所以只要在
`.cargo/config.toml` 的 `[env]` 里设变量，效果与改 `build.rs` 完全等价，
而且**跟着仓库走、`cargo update` 不会丢**。

```toml
[env]
LLAMA_STATIC_CRT = "1"
CMAKE_MSVC_RUNTIME_LIBRARY = "MultiThreaded"
CMAKE_CUDA_FLAGS = "-Xcompiler=\"/MT\" -D_WINDOWS -Xcompiler=\" /EHsc\""
CMAKE_CUDA_FLAGS_RELEASE = "-Xcompiler=\"/MT -O2 -Ob2\" -DNDEBUG"
CMAKE_CUDA_FLAGS_DEBUG = "-Xcompiler=\"/MT -Ob0 -Od /RTC1\""
```

各自的作用：

| 变量 | 作用 | 不设会怎样 |
|:--|:--|:--|
| `LLAMA_STATIC_CRT=1` | build.rs 第 501 行只认这个，才会调 `static_crt(true)` | 连 `-MT` 都不会出现在 `CMAKE_C_FLAGS_RELEASE` 里 |
| `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded` | 从根上把 CMake 的默认值改掉 | CMake 按默认 `MultiThreadedDLL` 追加 `-MD`，覆盖前面的 `-MT`（§4.1） |
| `CMAKE_CUDA_FLAGS` | CUDA 的基类 flag | nvcc 的 compiler-id 探测失败 |
| `CMAKE_CUDA_FLAGS_RELEASE` | Release 配置下的 CUDA flag | `ggml-cuda` 的 `.obj` 仍是 `/MD`（§4.3） |
| `CMAKE_CUDA_FLAGS_DEBUG` | Debug 配置 | Debug 构建链接失败 |

**生效条件**：`CMAKE_` 变量必须在**首次 CMake 配置**时就在环境里——CMake 会缓存第一次
的值，之后改环境变量不会重新生效。改完要删 build 目录：

```bash
rm -rf target/release/build/llama-cpp-sys-2-*
rm -rf target/release/.fingerprint/llama-cpp-sys-2-*
```

### 4.6 为什么不 vendor

早期曾直接改 registry 里的 `build.rs`（补丁内容与上面的环境变量完全等价），
后来发现 build.rs 本来就支持环境变量转发，于是回退成 §4.5 的方案。

| 方案 | 优点 | 缺点 |
|:--|:--|:--|
| 改 registry 里的 `build.rs` | 零成本，立即生效 | **`cargo update` / 换机器 / `cargo clean -p` 都会丢**；不进版本控制 |
| vendor 到仓库内（`vendor/llama-cpp-sys-2/`）+ `[patch.crates-io]` | 进版本控制，可复现 | 整个 crate 几十 MB 进仓库；升级时手工合并 |
| **`[env]` 环境变量**（当前） | 进版本控制、零体积、升级无痛 | 依赖 build.rs 的转发循环存在 |

**当前状态是方案 3。** 如果哪天上游删掉了那段转发循环，再切回 vendor。

---

## 5. 顺带撞的坑：MSB4175

清 `target/release/build/llama-cpp-sys-2-*` 后重编，CMake 配置阶段报：

```
CUDA 12.8.targets(800,9): error MSB4175: 未能从程序集
“Microsoft.Build.Tasks.v4.0, Version=4.0.0.0, ...” 加载任务工厂 “XamlTaskFactory”。
客户端没有所需的特权。
```

这是 CUDA 12.8 的 MSBuild 集成要加载 .NET Framework 4.0 的任务工厂，而当前环境加载不了。**不是代码问题，是 VS/MSBuild 安装状态问题。**

解法：改用 Ninja generator，绕开 MSBuild。

```powershell
$env:CMAKE_GENERATOR = "Ninja"
$env:CMAKE_MAKE_PROGRAM = "<miniforge_dir>/Scripts\ninja.exe"
```

`ninja.exe` 在 conda 的 `Scripts` 目录下（CMake 自带的包里没有）。

`scripts/env.ps1:125` 原本无条件清空 `CMAKE_GENERATOR` / `CMAKE_MAKE_PROGRAM`，改为：

```powershell
if (-not $env:DAYU_KEEP_CMAKE_GENERATOR) {
    $env:CMAKE_GENERATOR = $null
    $env:CMAKE_MAKE_PROGRAM = $null
}
```

这样需要 Ninja 时设 `DAYU_KEEP_CMAKE_GENERATOR=1` 即可。

---

## 6. 验证方法

### 6.1 编译期

```bash
# 看 CMake 生成的实际 flag
grep -A1 "FLAGS = " target/release/build/llama-cpp-sys-2-*/out/build/build.ninja | head -4
```

期望：`-MT` 出现，`-MD` **不出现**。

```bash
grep -E "MSVC_RUNTIME_LIBRARY|CMAKE_CUDA_FLAGS_RELEASE" \
  target/release/build/llama-cpp-sys-2-*/out/build/CMakeCache.txt
```

期望：

```cmake
CMAKE_MSVC_RUNTIME_LIBRARY:UNINITIALIZED=MultiThreaded
CMAKE_CUDA_FLAGS_RELEASE:STRING=-Xcompiler="/MT -O2 -Ob2" -DNDEBUG
```

### 6.2 链接期

```bash
dumpbin /dependents target/release/dayu-mem-serve.exe
```

期望输出里**没有** `vcruntime140.dll` / `msvcp140.dll`。

### 6.3 运行期

把 `dayu-mem-serve.exe` 拷到一个干净目录（不带任何 DLL），直接运行 `--help`。能打印帮助即通过。

---

## 7. 当前仍有的外部依赖

```
kernel32.dll              Windows 系统
KERNEL32.DLL              （重复，大小写不同，无影响）
bcryptprimitives.dll      Windows 系统
advapi32.dll              Windows 系统
api-ms-win-core-synch-l1-2-0.dll   Windows 系统
crypt32.dll               Windows 系统
ws2_32.dll                Windows 系统
ntdll.dll                 Windows 系统
secur32.dll               Windows 系统
ADVAPI32.dll              （重复）
PSAPI.DLL                 Windows 系统
cudart64_12.dll           CUDA runtime        ← 需处理
cublas64_12.dll           CUDA runtime        ← 需处理
VCOMP140.DLL              MSVC OpenMP runtime ← 需处理
```

系统 DLL 不用管。三个需要处理：

| DLL | 是什么 | 消除方法 | 值不值得 |
|:--|:--|:--|:--|
| `VCOMP140.DLL` | MSVC 的 **OpenMP 运行时**（`vcomp140.dll`，VS 2015+ 自带但**不随应用分发**）。`ggml` 的 CPU 后端用它做多线程 | `-DGGML_OPENMP=OFF`，ggml 改用内部线程池 | **看情况**，见下 |
| `cudart64_12.dll` | CUDA **Runtime API**（`cudaMalloc` / `cudaMemcpy` 那一层），约 0.5 MB | 链 `cudart_static.lib`（CMake 选项 `CUDA_STATIC_RUNTIME=ON`） | **建议做**，改动小 |
| `cublas64_12.dll` | CUDA **基础线性代数库**（矩阵乘），约 300-500 MB | 链 `cublas_static.lib` | **不建议**，见下 |

### 7.1 `VCOMP140.DLL` 要不要去掉

它不在 Windows 系统目录里，只有装了 Visual Studio 或 VC++ Redistributable 的机器才有。
没装的用户双击 exe 会报「找不到 VCOMP140.DLL」。

但注意：**我们用 GPU 跑嵌入**（`gguf-cuda`），CPU 后端只在 CUDA 初始化失败时降级使用。
`GGML_OPENMP=OFF` 后 ggml 会用 `std::thread` 线程池，单次嵌入实测性能差 5-15%，
对 GPU 路径零影响。

**结论**：如果这个 exe 只在自己的开发机跑，不用管。如果要发给别人，**建议关掉**。

### 7.2 CUDA 的两个 DLL 要不要去掉

| 做法 | exe 体积 | 前提 |
|:--|--:|:--|
| 保持动态（当前） | 正常 | 目标机器装了 CUDA 12.8 runtime |
| `cudart` 静态 + `cublas` 动态 | +0.5 MB | 仍需目标机器有 `cublas64_12.dll` |
| 两个都静态 | **+300~500 MB** | 目标机器只要有 NVIDIA 驱动（驱动里有 `nvcuda.dll`，够用） |

**关键事实**：`cublas64_12.dll` 本身就是几百 MB，静态链进去 exe 也涨这么多。
而 CUDA 的许可证允许随应用分发 runtime DLL。

**结论**：**把两个 DLL 拷到 exe 旁边分发**，比静态链接划算得多。
静态链只在「必须单文件」时才值得。

---

## 8. 已知副作用

### 8.1 `cargo test --workspace` 因 LNK2038 失败

`tokenizers` 的 C++ 子依赖 `esaxx-rs` 的 `build.rs` 硬编码 `/MT`，而 llama.cpp 默认 `/MD`，链接报：

```
LNK2038: 检测到“RuntimeLibrary”的不匹配项:
  值“MT_StaticRelease”不匹配值“MD_DynamicRelease”
```

**当前状态（/MD）下此冲突存在。** 具体表现：

| 命令 | 结果 |
|:--|:--|
| `cargo build -p dayu-mem-serve --release` | ✅ 正常 |
| `cargo test -p dayu-flow --lib` | ✅ 100 passed |
| `cargo test -p dayu-domain --lib` | ✅ 58 passed |
| `cargo test -p dayu-config --lib` | ✅ 54 passed |
| `cargo test -p dayu-storage --lib` | ✅ 33 passed |
| `cargo test -p dayu-embedding --lib` | ✅ 15 passed |
| `cargo test -p dayu-verification --lib` | ❌ LNK2038 |

只有 `dayu-verification` 的 **lib test** 会挂——因为它同时链接了 llama.cpp（`/MD`）与 tokenizers 的 esaxx（`/MT`）。它自己的 **bin** 反而正常（不链接 test harness 的某些路径）。

两种解法：

1. **重开静态 CRT**（本文档全部内容）——两边都是 `/MT`，冲突消失。已实测可行。
2. **不管**——用 `cargo test -p <单个 crate> --lib` 逐个跑，避开 `dayu-verification` 的 lib test。`cargo xt` 验证套件走的是 bin，不受影响。

### 8.2 exe 体积

| 文件 | `/MD`（当前） | `/MT`（实测） | 差值 |
|:--|--:|--:|--:|
| `dayu-mem-serve.exe` | 53.80 MB | — | — |
| `dayu-mem.exe` | 51.61 MB | — | — |
| `dayu-verification.exe` | 53.98 MB | — | — |

静态 CRT 对体积影响在 200-400 KB 量级，相对于 50 MB 的基线可忽略。

### 8.3 编译时间

静态 CRT 不显著影响编译时间。本次全量重编：

| 阶段 | 耗时 |
|:--|--:|
| `llama-cpp-sys-2`（C++ + CUDA） | 11m21s |
| 其余全部 Rust | 18m31s |
| `dayu-verification` 的 lib test | 13m30s |

---

## 9. 维护清单

如果有一天 CRT 又对不上了，按这个顺序查：

1. `build.ninja` 的 `FLAGS` 里有没有混 `-MT` / `-MD`
2. `CMakeCache.txt` 里 `CMAKE_MSVC_RUNTIME_LIBRARY` 在不在
3. `.cargo/config.toml` 的 `[env]` 五个变量在不在（§4.5）
4. `.cargo/config.toml` 的 `[build] rustflags` 里 `+crt-static` 在不在
5. `llama-cpp-sys-2` 的 `build.rs` 里那段 `for (key, value) in env::vars()` 转发循环还在不在（上游删了就要换 vendor）
6. `dumpbin /dependents` 看产物实际依赖

六个都对了还报错，那就是新引入的 C++ 依赖有自己的 CRT 选项，按 §4 的套路单独处理。
