//! 安装根目录解析
//!
//! # 为什么需要它
//!
//! 发布包是这样一个目录：
//!
//! ```text
//! dayu-mem-v0.1.0-win64-cuda/
//! ├── bin/
//! │   ├── dayu.exe
//! │   └── dayu-mem-serve.exe
//! ├── config.toml
//! └── models/
//! ```
//!
//! 用户双击 `bin/dayu-mem-serve.exe` 时，**当前工作目录是 `bin/`**（Windows
//! 资源管理器就是这么干的），而不是解压根目录。如果配置和模型路径都写成
//! 相对 CWD，用户必须先进命令行 `cd` 到根目录才能跑起来——这是发布包最
//! 常见的「解压后不能用」。
//!
//! 所以路径统一以**安装根目录**为基准：从可执行文件所在目录向上找，第一个
//! 含 `config.toml` 的目录就是根目录。
//!
//! # 开发时的行为
//!
//! 开发时仓库根没有 `config.toml`（配置在 `config/` 子目录里，有多份），
//! 所以 `install_root()` 会退到「含 `config/default.toml` 的目录」，
//! 也就是仓库根。这样 `just serve` 之类不带 `--config` 的调用仍然能工作。
//!
//! 找不到任何标志文件时返回当前工作目录，保持旧行为不 panic。

use std::path::{Path, PathBuf};

/// 发布包根目录的标志文件
const RELEASE_MARKER: &str = "config.toml";

/// 开发仓库根目录的标志文件
const DEV_MARKER: &str = "config/default.toml";

/// 向上查找的最大层数
///
/// 从 `target/release/deps/foo.exe` 到仓库根是 3 层；留 8 层余量，
/// 再深就说明布局异常，继续向上找只是浪费 syscall。
const MAX_DEPTH: usize = 8;

/// 返回安装根目录
///
/// 查找顺序：
/// 1. 从 `current_exe()` 所在目录逐层向上，找第一个含 `config.toml` 的目录；
/// 2. 再找第一个含 `config/default.toml` 的目录；
/// 3. 都找不到则返回 `current_dir()`。
///
/// 返回值**不保证**目录存在（第 3 种情况可能失败后回退到 `.`）。
pub fn install_root() -> PathBuf {
    if let Some(root) = find_upward(RELEASE_MARKER) {
        return root;
    }
    if let Some(root) = find_upward(DEV_MARKER) {
        return root;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// 从可执行文件所在目录向上找含 `marker` 的目录
fn find_upward(marker: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent();
    for _ in 0..MAX_DEPTH {
        let d = dir?;
        if d.join(marker).is_file() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// 把可能是相对的路径解析到安装根目录下
///
/// - 绝对路径原样返回；
/// - 相对路径拼到 `install_root()` 上；
/// - 空字符串原样返回（让上层报「未配置」而不是拼出一个目录路径）。
pub fn resolve(path: impl AsRef<Path>) -> PathBuf {
    let p = path.as_ref();
    if p.as_os_str().is_empty() || p.is_absolute() {
        return p.to_path_buf();
    }
    install_root().join(p)
}

/// 默认 profile 名
///
/// serve 与 cli 必须一致，否则 `dayu merge` 改的库网页上看不到。
pub const DEFAULT_PROFILE: &str = "human";

/// 库文件名：`{profile}_dayu_mem.tdb`
///
/// 用 Unicode-aware 的 `is_alphanumeric`：`小红`、`あい`、`Ж` 都是合法文件名，
/// 不能因为不是 ASCII 就被抹成下划线——否则不同中文角色名会撞到同一个库。
/// 空串回落到 `DEFAULT_PROFILE`，避免产出 `_dayu_mem.tdb` 这种无主文件。
pub fn db_file_name(profile: &str) -> String {
    let safe: String = profile
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let name = if safe.is_empty() { DEFAULT_PROFILE } else { &safe };
    format!("{name}_dayu_mem.tdb")
}

/// serve 的库目录：`<install_root>/out/serve-store`
pub fn default_store_dir() -> PathBuf {
    install_root().join("out/serve-store")
}

/// 默认 profile 的库文件完整路径
///
/// `dayu-mem-cli` 默认打开它；`dayu-mem-serve` 的 `store_dir` + `db_file_name(profile)`
/// 必须拼出同一个位置。
pub fn default_store_path() -> PathBuf {
    store_path_for(DEFAULT_PROFILE)
}

/// 指定 profile 的库文件完整路径
///
/// 与 `dayu-mem-serve` 的 `Registry::db_path(profile)` 同构：同一个 profile 名
/// 在两边指向同一个文件。空串回落 `DEFAULT_PROFILE`。
pub fn store_path_for(profile: &str) -> PathBuf {
    default_store_dir().join(db_file_name(profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_keeps_absolute() {
        let abs = if cfg!(windows) { r"C:\x\y.gguf" } else { "/x/y.gguf" };
        assert_eq!(resolve(abs), PathBuf::from(abs));
    }

    #[test]
    fn resolve_keeps_empty() {
        assert_eq!(resolve(""), PathBuf::from(""));
    }

    #[test]
    fn resolve_joins_relative() {
        let got = resolve("models/a.gguf");
        assert!(got.is_absolute() || got.starts_with("models") == false);
        assert!(got.ends_with("models/a.gguf") || got.ends_with(r"models\a.gguf"));
    }

    #[test]
    fn install_root_is_absolute_or_dot() {
        let root = install_root();
        assert!(root.is_absolute() || root == PathBuf::from("."));
    }
}
