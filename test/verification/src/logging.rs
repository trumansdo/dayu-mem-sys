//! 进程级日志初始化
//!
//! `tracing_subscriber::init` 全局只能装一次，而 `cargo test` 的所有用例
//! 跑在同一个进程里。所以日志目录必须在**进程第一次调用**时定下来，
//! 之后所有用例共享——这一个目录就是「一次 run」。
//!
//! 想指定目录：设 `DAYU_TEST_LOG_DIR`。不设则落在
//! `test/artifacts/_logs/<进程启动时间>/`。

use std::path::PathBuf;
use std::sync::OnceLock;

use dayu_observability::ObservabilityGuard;

/// 初始化结果：目录 + guard
///
/// guard 必须活到进程退出，否则非阻塞写入线程的缓冲会丢。
/// 放在 `static` 里天然满足（`static` 不 drop）。
static GUARD: OnceLock<Option<(PathBuf, ObservabilityGuard)>> = OnceLock::new();

/// 初始化进程级日志，返回本次 run 的日志目录
///
/// 目录优先级：`dir` 参数 > `DAYU_TEST_LOG_DIR` > `test/artifacts/_logs/<stamp>/`。
///
/// 重复调用返回首次的目录。初始化失败返回 `None` 并打印到 stderr
/// ——测试不该因为日志写不出来而失败。
pub fn init_once(dir: Option<&std::path::Path>) -> Option<PathBuf> {
    GUARD
        .get_or_init(|| {
            let dir = dir
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("DAYU_TEST_LOG_DIR").map(PathBuf::from))
                .unwrap_or_else(default_dir);

            let dir_str = dir.to_string_lossy().to_string();
            match dayu_observability::init(&dir_str, "info", 3, true, 3) {
                Ok(guard) => Some((dir, guard)),
                Err(e) => {
                    eprintln!("[dayu-test] 日志初始化失败（{dir_str}）：{e}");
                    None
                }
            }
        })
        .as_ref()
        .map(|(dir, _)| dir.clone())
}

/// 把日志缓冲刷到磁盘
///
/// 非阻塞写入的缓冲只有写满或 guard drop 时才落盘。测试进程把 guard
/// 存在 `static` 里永不 drop，不显式调一次就是空文件。
pub fn flush() {
    if let Some(Some((_, guard))) = GUARD.get() {
        guard.flush();
    }
}

/// 默认目录：`test/artifacts/_logs/<进程启动时间>`
///
/// 用 `stamp()` 而不是 `run` 的名字，因为 `init` 只调一次，
/// 而 `run` 是每个用例各建一个。
fn default_dir() -> PathBuf {
    crate::paths::artifacts_dir()
        .join("_logs")
        .join(crate::paths::stamp())
}
