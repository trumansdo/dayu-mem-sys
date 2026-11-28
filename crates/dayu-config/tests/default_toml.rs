//! `config/default.toml` 必须能被 `Config` 反序列化并通过校验
//!
//! 这个文件是 `dayu-serve --preset visual` 的默认配置，改它的时候
//! 很容易漏字段或写错类型——只有真正解析一遍才能发现。

use dayu_config::validate_config;
use dayu_domain::types::Config;

fn load() -> Config {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/default.toml");
    let text = std::fs::read_to_string(path).expect("读不到 config/default.toml");
    toml::from_str(&text).expect("config/default.toml 无法反序列化成 Config")
}

#[test]
fn default_toml_parses_and_validates() {
    validate_config(&load()).expect("config/default.toml 未通过校验");
}

/// 决策模型段的默认值必须与 GGUF 自带的 `readout_config.json` 一致
///
/// 这三个 id 是模型词表里的固定 token，写错的话加载时会报
/// `verify_slot_tokens` 失败——这里提前锁住，避免改默认值时手滑。
#[test]
fn default_toml_decision_model_matches_gguf_readout() {
    let d = load().decision_model;

    assert_eq!(d.token_yes, 9542, "\" yes\" 的 token id");
    assert_eq!(d.token_no, 874, "\" no\" 的 token id");
    assert_eq!(d.token_arrow, 1411, "\" ->\" 的 token id");
    assert!(
        (d.temperature - 0.880_054_682_178_933_2).abs() < 1e-12,
        "温度必须等于 readout_config.json 的 temperatures.global"
    );
    assert!(!d.enabled, "默认不启用决策模型——需显式开 feature 并改 judge_backend");
}
