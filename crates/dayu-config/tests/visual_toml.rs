//! `config/visual.toml` 的 `_base` 继承
//!
//! 这份文件只覆盖 4 个嵌入相关字段，其余全部继承 `default.toml`。
//! 这里锁三件事：
//!   1. `_base` 能被解析并合并
//!   2. 覆盖的 4 项确实生效
//!   3. 未覆盖的字段确实来自 base（取一个非平凡值验证，而不是随便挑一个 0）

use dayu_domain::Config;

const VISUAL: &str = "config/visual.toml";

/// 加载走的是 `ConfigManager::from_file`，与生产路径一致——
/// 这样测的是真实加载器，而不是测试里另写一套合并逻辑。
fn load() -> Config {
    // 测试的工作目录是 crate 根（crates/dayu-config），要回到仓库根
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(VISUAL);
    dayu_config::ConfigManager::from_file(&path)
        .expect("config/visual.toml 加载失败")
        .snapshot()
        .as_ref()
        .clone()
}

#[test]
fn overrides_embedding_backend() {
    let cfg = load();
    assert_eq!(cfg.embedding_backend, "http");
    assert_eq!(cfg.embedding_api_base, "http://127.0.0.1:1234/v1");
    assert_eq!(cfg.embedding_api_key, "lm-studio");
    assert_eq!(cfg.embedding_api_model, "text-embedding-qwen3-embedding-0.6b");
}

#[test]
fn inherits_rest_from_default() {
    let cfg = load();
    let base = Config::default();
    // 挑几个不同层级的字段：顶层标量、顶层枚举、子表
    assert_eq!(cfg.total_water_budget, base.total_water_budget);
    assert_eq!(cfg.split_mode, base.split_mode);
    assert_eq!(cfg.merge.write_threshold, base.merge.write_threshold);
    assert_eq!(
        cfg.decision_model.temperature,
        base.decision_model.temperature
    );
}
