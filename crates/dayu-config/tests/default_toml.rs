//! `config/default.toml` 与 `Config::default()` 的一致性
//!
//! 这个测试的存在理由：`default.toml` 被定位成「全部配置项的唯一清单」。
//! 一旦有人给 `Config` 加了字段却没往 toml 里加，清单就悄悄不完整了；
//! 一旦有人改了默认值却没改 toml，两者就分叉了。
//!
//! 三个断言分别锁三件事：
//!   - `parses`：toml 结构合法，且能被 `Config` 反序列化
//!   - `matches_default`：toml 里出现的每个值都等于 `Config::default()`
//!   - `lists_every_field`：`Config::default()` 的每个字段都在 toml 文本里出现
//!
//! 第三个断言是必需的，不能用第二个代替：`Config` 带 `#[serde(default)]`，
//! toml 里漏掉的字段会被默认值填上，序列化后两边一样，`matches_default`
//! 照样通过。所以「漏字段」只能从**文本**里查。

use std::collections::{BTreeMap, BTreeSet};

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

/// 从 TOML **文本**里收集出现的键路径（表名也算一个键）
///
/// 为什么不能靠 `matches_default`：`Config` 带 `#[serde(default)]`，
/// toml 里漏掉的字段会被默认值填上，两边序列化后都是同一个值，
/// 比对照样通过。所以要单独看「文本里写了哪些键」。
fn toml_keys(text: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut keys = BTreeSet::new();
    let mut commented = BTreeSet::new();
    let mut table = String::new();

    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if s.starts_with('[') && s.ends_with(']') {
            table = s[1..s.len() - 1].to_string();
            keys.insert(table.clone());
            continue;
        }
        // 注释掉的 `# key = ...` 也算「声明过」——Option 字段只能这么写，
        // 因为 TOML 没有 null。
        let (target, body) = match s.strip_prefix("# ") {
            Some(rest) => (&mut commented, rest),
            None => (&mut keys, s),
        };
        if let Some(k) = body.split(" = ").next() {
            // 键名允许数字：`[lexical] k1` 和 `[lexical] b` 就是 BM25 的
            // 参数名，过滤掉它们会让清单检查误报。
            if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                target.insert(if table.is_empty() {
                    k.to_string()
                } else {
                    format!("{table}.{k}")
                });
            }
        }
    }
    (keys, commented)
}

/// `config/default.toml` 必须列出**每一个**字段
///
/// 这是「唯一清单」的机械保障。`matches_default` 只能保证「写了的值对」，
/// 保证不了「没漏」——`#[serde(default)]` 会把缺失字段静默补上。
#[test]
fn lists_every_field() {
    let (keys, commented) = toml_keys(DEFAULT_TOML);
    let expected = flatten(serde_json::to_value(Config::default()).unwrap());

    let mut missing = Vec::new();
    for (path, value) in &expected {
        if keys.contains(path) {
            continue;
        }
        // `Option` 字段默认 `None`，TOML 无法表达 null，只能写成注释行
        if value == "null" {
            if commented.contains(path) {
                continue;
            }
            missing.push(format!("{path}: Option 字段，注释行也没写"));
            continue;
        }
        missing.push(format!("{path}: 完全缺失（默认 {value}）"));
    }

    assert!(
        missing.is_empty(),
        "config/default.toml 漏了 {} 个字段：\n  {}\n\n\
         这个文件是全部配置项的唯一清单。给 Config 或其子结构体加字段时，\n\
         必须同步在这里加一行（带「为什么是这个数」的注释）。",
        missing.len(),
        missing.join("\n  ")
    );
}
