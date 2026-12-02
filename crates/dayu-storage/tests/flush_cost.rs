//! 测 `flush()` 在真实库上的耗时
//!
//! 目的：确认回放里每轮 2.8s 的归档耗时是否由 `flush()` 的全量持久化造成。
//!
//! 运行：
//!   ./build.sh cargo test -p dayu-storage --test flush_cost -- --nocapture --ignored

use std::path::Path;
use std::time::Instant;

use dayu_storage::trivium::TriviumStorage;

#[tokio::test]
#[ignore]
async fn flush_cost_on_real_store() {
    let path = std::env::var("DAYU_STORE")
        .unwrap_or_else(|_| "test/artifacts/replay-gpu/store/default_dayu_mem.tdb".to_string());

    if !Path::new(&path).exists() {
        eprintln!("跳过：{path} 不存在");
        return;
    }

    let t = Instant::now();
    let store = TriviumStorage::open_checked(&path, 1024, None).expect("open");
    println!("open_checked: {:?}", t.elapsed());

    // 干净库上 flush：dirty=0 时应当几乎零成本
    for i in 0..3 {
        let t = Instant::now();
        store.flush().expect("flush");
        println!("flush #{i}（无写入）: {:?}", t.elapsed());
    }

    let _ = store;
}
