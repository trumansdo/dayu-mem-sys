//! `config/default.toml` 与 `Config::default()` 的一致性
//!
//! 这个测试的存在理由：`default.toml` 被定位成「全部配置项的唯一清单」。
//! 一旦有人给 `Config` 加了字段却没往 toml 里加，清单就悄悄不完整了；
//! 一旦有人改了默认值却没改 toml，两者就分叉了。
//!
//! 两条断言分别锁这两个方向：
//!   - `parses`：toml 结构合法，且能被 `Config` 反序列化
//!   - `matches_default`：toml 里的每个值都等于 `Config::default()` 的对应字段
//!
//! 第二个断言天然覆盖「漏字段」——toml 少了字段，`toml::Value` 里就没有那个
//! key，而 `Config::default()` 序列化出来有，比较时暴露。

use std::collections::BTreeMap;

use dayu_domain::Config;

const DEFAULT_TOML: &str = include_str!("../../../config/default.toml");

#[test]
fn parses() {
    let cfg: Config = toml::from_str(DEFAULT_TOML).expect("config/default.toml 解析失败");
    // 反序列化成功即证明所有键名拼写正确、类型匹配。
    // 这里再确认一次「解析结果不是空的」——防止 toml 被误清空后测试仍绿。
    assert_eq!(
        cfg.total_water_budget,
        Config::default().total_water_budget,
        "解析出的配置与默认值不一致，说明 toml 里的值与代码默认值已分叉"
    );
}

/// 把任意 serde 值拍平成 `路径 -> 标量` 的映射。
///
/// 拍平是为了绕开 toml 不支持 null 的问题：`Config` 里有 `Option` 字段
/// （`db_path` / `embedding_dim` / `lexicon_path` …），`None` 在 toml 里
/// 只能「省略」，没法显式表达。拍平后 `None` 直接不出现在映射里，
/// 与 toml 的省略语义自然对齐。
fn flatten(value: serde_json::Value) -> BTreeMap<String, String> {
    fn walk(prefix: &str, v: &serde_json::Value, out: &mut BTreeMap<String, String>) {
        match v {
            serde_json::Value::Object(map) => {
                for (k, child) in map {
                    let path = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&path, child, out);
                }
            }
            serde_json::Value::Null => {}
            other => {
                out.insert(prefix.to_string(), other.to_string());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk("", &value, &mut out);
    out
}

#[test]
fn matches_default() {
    let from_toml: Config = toml::from_str(DEFAULT_TOML).expect("config/default.toml 解析失败");
    let expected = flatten(serde_json::to_value(Config::default()).unwrap());
    let actual = flatten(serde_json::to_value(&from_toml).unwrap());

    // 先比「值」：两边都有的键，值必须一致
    let mut diffs = Vec::new();
    for (k, v) in &expected {
        match actual.get(k) {
            Some(a) if a == v => {}
            Some(a) => diffs.push(format!("{k}: toml={a} default={v}")),
            None => diffs.push(format!("{k}: toml 缺失（默认 {v}）")),
        }
    }

    assert!(
        diffs.is_empty(),
        "config/default.toml 与 Config::default() 不一致（{} 处）：\n  {}\n\n\
         修法：同步 config/default.toml 的值，或在 crates/dayu-domain/src/types/config.rs\n\
         里改默认值后重新导出。",
        diffs.len(),
        diffs.join("\n  ")
    );
}
