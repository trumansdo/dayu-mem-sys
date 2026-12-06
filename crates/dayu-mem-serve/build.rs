//! 构建脚本：`embedded-frontend` 特性开启时，自动把前端构建到 `web/dist`。
//!
//! 背景：`rust-embed` 在编译期读取 `web/dist`，把每个文件塞进二进制。如果前端
//! 源码改了却没重新构建，嵌进去的就是旧资源，且**编译不会报错**——只能靠运行时
//! 肉眼发现。这里在编译期兜底，把「忘了构建」变成不可能。
//!
//! 增量判断：比较前端源文件与 `web/dist/dayu-web_bg.wasm` 的 mtime，只有源更新
//! 才重建，避免每次 `cargo build` 都白等 30–60 秒。
//!
//! 为什么不用 `web/build.sh`：Windows 上裸 `bash` 会解析到 WSL 的 bash，而 WSL
//! 无法访问 `D:\` 路径、也可能缺 `/bin/bash`（实测报 `execvpe(/bin/bash) failed`）。
//! 把三步构建（cargo build → wasm-bindgen → 拷静态资源）用 Rust 重写，跨平台可靠，
//! 也让失败原因以编译错误的形式直接暴露。
//!
//! 嵌套 cargo 的可行性：`web` 是独立 workspace（`[workspace]` 空表），构建目录是
//! `web/target`，与主 workspace 的 `target/` 互不干扰，不会与外层 cargo 抢构建锁。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// 产物存在性哨兵：用 wasm 而不是 index.html，因为它是三步里最晚生成的。
const DIST_ENTRY: &str = "dayu-web_bg.wasm";
const WASM_TARGET: &str = "wasm32-unknown-unknown";
const CRATE_NAME: &str = "dayu-web";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    // 未开启特性时什么都不做：默认构建路径不碰前端工具链。
    if std::env::var_os("CARGO_FEATURE_EMBEDDED_FRONTEND").is_none() {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR 由 cargo 注入"));
    let web_dir = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("dayu-mem-serve 位于 crates/ 下，其父父目录才是仓库根")
        .join("web");

    // 只监听源，不监听 `dist`：dist 是本脚本写出来的，监听它会形成自触发循环。
    for rel in ["src", "js", "index.html", "styles.css", "Cargo.toml"] {
        println!("cargo:rerun-if-changed={}", web_dir.join(rel).display());
    }

    let dist_entry = web_dir
        .join("dist")
        .join(DIST_ENTRY);
    if !needs_rebuild(&web_dir, &dist_entry) {
        return;
    }

    if let Err(msg) = build_frontend(&web_dir) {
        panic!("前端构建失败：{msg}");
    }
}

/// 前端源比产物新（或产物缺失）时返回 `true`。
fn needs_rebuild(web_dir: &Path, dist_entry: &Path) -> bool {
    let Ok(dist_time) = fs::metadata(dist_entry).and_then(|m| m.modified()) else {
        return true;
    };

    let dirs = ["src", "js"];
    let files = ["index.html", "styles.css", "Cargo.toml"];

    dirs.iter()
        .filter_map(|rel| newest_mtime(&web_dir.join(rel)))
        .chain(files.iter().filter_map(|rel| {
            fs::metadata(web_dir.join(rel))
                .ok()?
                .modified()
                .ok()
        }))
        .any(|t| t > dist_time)
}

/// 递归取目录内最新 mtime；目录不存在时返回 `None`。
fn newest_mtime(dir: &Path) -> Option<SystemTime> {
    let mut newest = fs::metadata(dir)
        .ok()
        .and_then(|m| m.modified().ok());
    for entry in fs::read_dir(dir)
        .ok()?
        .flatten()
    {
        let path = entry.path();
        let candidate = if path.is_dir() {
            newest_mtime(&path)
        } else {
            fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
        };
        if let Some(t) = candidate {
            newest = Some(newest.map_or(t, |cur| cur.max(t)));
        }
    }
    newest
}

/// 三步构建：编译 wasm → wasm-bindgen → 拷贝静态资源。
fn build_frontend(web_dir: &Path) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());

    // [0/3] three.js 是运行时动态 import 的，必须随 dist 一起拷走。
    // `node_modules/` 不入库，新 clone 的仓库里没有——不装就卡在第 3 步。
    let three = web_dir.join("node_modules/three/build/three.module.js");
    if !three.is_file() {
        // Windows 上 `Command::new("npm")` 不会按 PATHEXT 找 `npm.cmd`，
        // 必须写全名。`find_tool` 只扫 CARGO_HOME/bin（wasm-bindgen 在那），
        // npm 不适用。
        #[cfg(windows)]
        let npm = "npm.cmd";
        #[cfg(not(windows))]
        let npm = "npm";
        run(npm, &["install", "--no-audit", "--no-fund"], web_dir, "安装前端依赖")?;
    }

    // [1/3] 编译到 wasm32。`web` 是独立 workspace，cwd 必须在 web 下，
    // 否则 cargo 会把它当成主 workspace 的成员、用 host target 编译而失败。
    run(&cargo, &["build", "--release", "--target", WASM_TARGET], web_dir, "编译 wasm")?;

    // [2/3] wasm-bindgen 生成 JS 胶水层
    let wasm_bindgen = find_tool("wasm-bindgen")?;
    let dist = web_dir.join("dist");
    let _ = fs::remove_dir_all(&dist); // 不存在时忽略
    fs::create_dir_all(&dist).map_err(|e| format!("创建 {} 失败：{e}", dist.display()))?;

    let wasm = web_dir
        .join("target")
        .join(WASM_TARGET)
        .join("release")
        .join(format!("{CRATE_NAME}.wasm"));
    if !wasm.is_file() {
        return Err(format!("未找到 wasm 产物：{}", wasm.display()));
    }

    run(
        wasm_bindgen
            .to_str()
            .unwrap_or("wasm-bindgen"),
        &[
            "--target",
            "web",
            "--no-typescript",
            "--out-dir",
            dist.to_str()
                .ok_or("dist 路径非 UTF-8")?,
            "--out-name",
            CRATE_NAME,
            wasm.to_str()
                .ok_or("wasm 路径非 UTF-8")?,
        ],
        web_dir,
        "wasm-bindgen",
    )?;

    // [3/3] 静态资源。`js/` 是运行时动态 import 的，不经 wasm-bindgen、
    // 也不会被任何打包器收集——必须原样拷过去，漏了就是画布一片空白。
    for rel in ["index.html", "styles.css"] {
        copy_file(&web_dir.join(rel), &dist.join(rel))?;
    }
    copy_file(&web_dir.join("node_modules/three/build/three.module.js"), &dist.join("three.module.js"))?;
    copy_dir(&web_dir.join("js"), &dist.join("js"))?;

    Ok(())
}

/// 执行命令并在失败时返回带上下文的错误（含 stdout/stderr 尾部）。
fn run(program: &str, args: &[&str], cwd: &Path, what: &str) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd);
    strip_inherited_cargo_env(&mut cmd);

    let output = cmd
        .output()
        .map_err(|e| format!("{what}：无法启动 `{program}`：{e}"))?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let tail: String = [stdout.as_ref(), stderr.as_ref()]
        .concat()
        .lines()
        .rev()
        .take(20)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");

    Err(format!("{what} 失败（退出码 {:?}）：\n{tail}", output.status.code()))
}

/// 剔除外层 cargo 注入给 build script 的环境变量。
///
/// 关键在于 `CARGO_ENCODED_RUSTFLAGS` / `RUSTFLAGS`：外层 cargo 会把当前 crate
/// 的 rustflags 编码后传进来，嵌套 cargo 继承后**优先级高于 `web/.cargo/config.toml`**，
/// 于是那份必需的 `-C link-arg=--no-gc-sections` 被覆盖掉，wasm 链接时
/// `__wbindgen_externref_table_*` 被当成未引用符号删除，wasm-bindgen 随即报
/// `failed to find the __wbindgen_externref_table_alloc function`。
///
/// `CARGO_HOME` 必须保留：嵌套 cargo 靠它找 registry 与工具链。
fn strip_inherited_cargo_env(cmd: &mut Command) {
    const POLLUTED: [&str; 10] = [
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_TARGET",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_TARGET_DIR",
        "CARGO_MANIFEST_DIR",
        "CARGO_PKG_NAME",
        "CARGO_CRATE_NAME",
        "CARGO_MAKEFLAGS",
        "CARGO_PRIMARY_PACKAGE",
    ];
    for key in POLLUTED {
        cmd.env_remove(key);
    }
}

/// 优先从 `CARGO_HOME/bin` 找工具（cygwin 下裸 `bash` 的 PATH 不可靠），
/// 找不到再交给系统 PATH。
fn find_tool(name: &str) -> Result<PathBuf, String> {
    if let Ok(home) = std::env::var("CARGO_HOME") {
        for candidate in [format!("{name}.exe"), name.to_string()] {
            let path = Path::new(&home)
                .join("bin")
                .join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Ok(PathBuf::from(name))
}

fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("拷贝 {} → {} 失败：{e}", from.display(), to.display()))
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("创建 {} 失败：{e}", to.display()))?;
    let entries = fs::read_dir(from).map_err(|e| format!("读取 {} 失败：{e}", from.display()))?;
    for entry in entries.flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            copy_file(&src, &dst)?;
        }
    }
    Ok(())
}
