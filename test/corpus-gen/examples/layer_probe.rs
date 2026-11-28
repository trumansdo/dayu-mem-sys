//! 六层校验的反向验证：故意把语料改坏，确认每一层真的能拦住。
//!
//! 「校验通过」本身不证明校验有效——可能只是它什么都没查。
//! 这个工具对每层构造一个最小破坏，检查 `validate_one` / `validate_quota`
//! 是否报出**期望的那一层**，以及**没有报出不该报的层**。
//!
//! 用法：
//!   cargo run --manifest-path test/corpus-gen/Cargo.toml --example layer_probe

use corpus_gen::schema::Corpus;
use corpus_gen::validate::{validate_one, validate_quota, Level};

/// 一条注入的错误：期望命中的层 + 破坏方式。
struct Probe {
    layer: Level,
    desc: &'static str,
    apply: fn(&mut Corpus),
}

fn probes() -> Vec<Probe> {
    vec![
        Probe {
            layer: Level::Schema,
            desc: "turn_idx 不连续",
            apply: |c| c.turns[1].turn_idx = 9,
        },
        Probe {
            layer: Level::Schema,
            desc: "at_turn 越界",
            apply: |c| c.probe.at_turn = c.turns.len() + 5,
        },
        Probe {
            layer: Level::Schema,
            desc: "content 全空白",
            apply: |c| c.turns[0].content = "   ".into(),
        },
        Probe {
            layer: Level::Schema,
            desc: "query 全空白",
            apply: |c| c.probe.query = " ".into(),
        },
        Probe {
            layer: Level::Schema,
            desc: "expected_recall 清空",
            apply: |c| c.probe.expected_recall.clear(),
        },
        Probe {
            layer: Level::Reference,
            desc: "source_turn 越界",
            apply: |c| {
                if let Some(e) = c.probe.expected_recall.first_mut() {
                    e.source_turn = c.turns.len() + 2;
                }
            },
        },
        Probe {
            layer: Level::Reference,
            desc: "reason 清空",
            apply: |c| {
                if let Some(e) = c.probe.expected_recall.first_mut() {
                    e.reason.clear();
                }
            },
        },
        Probe {
            layer: Level::Evidence,
            desc: "evidence 编造（不是子串）",
            apply: |c| {
                if let Some(e) = c.probe.expected_recall.first_mut() {
                    e.evidence = "这句话在原文里根本不存在ZZZ".into();
                }
            },
        },
        Probe {
            layer: Level::Evidence,
            desc: "evidence 清空",
            apply: |c| {
                if let Some(e) = c.probe.expected_recall.first_mut() {
                    e.evidence = " ".into();
                }
            },
        },
        Probe {
            layer: Level::Evidence,
            desc: "key_words 全不命中",
            apply: |c| c.key_words = vec!["ZZZ这个词不可能出现".into()],
        },
    ]
}

fn main() {
    let corpora = match load() {
        Ok(v) if !v.is_empty() => v,
        Ok(_) => {
            eprintln!("test/corpus/l1 里没有语料，先跑一次生成器");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("读取语料失败: {e}");
            std::process::exit(1);
        }
    };

    let base = corpora[0].clone();
    println!("基线语料: {}", base.corpus_id);
    let clean = validate_one(&base);
    println!(
        "  未注入时问题数 = {}  {}\n",
        clean.len(),
        if clean.is_empty() { "✅" } else { "⚠️ 基线本身就有问题" }
    );

    println!("{:<12} {:<30} {:>6} {:>8}", "期望层", "破坏方式", "命中", "多余层");
    println!("{}", "-".repeat(62));

    let mut all_ok = true;
    for p in probes() {
        let mut c = base.clone();
        (p.apply)(&mut c);
        let issues = validate_one(&c);
        let hit = issues.iter().any(|i| i.level == p.layer);
        // 只统计「比期望层更早」的误报：那是校验逻辑写错了。
        // 更晚的层被连带触发是正常的（L2 挂了 L3 自然也可能挂）。
        let extra: Vec<String> = issues
            .iter()
            .filter(|i| i.level < p.layer)
            .map(|i| i.level.to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if !hit || !extra.is_empty() {
            all_ok = false;
        }
        println!(
            "{:<12} {:<30} {:>6} {:>8}",
            p.layer.to_string(),
            p.desc,
            if hit { "✅" } else { "❌" },
            if extra.is_empty() {
                "-".to_string()
            } else {
                extra.join(",")
            }
        );
    }

    // L5/L6 是全量层，单独构造
    println!("\n{:<12} {:<30} {:>6}", "L4/quota", "同组全同场景", "");
    let mut a = base.clone();
    let mut b = base.clone();
    b.corpus_id = format!("{}-dup", a.corpus_id);
    b.probe.query = format!("{} 换个问法", a.probe.query);
    a.scenario = "same".into();
    b.scenario = "same".into();
    let q = validate_quota(&[a, b]);
    let hit = q.iter().any(|i| i.message.contains("同一个场景"));
    if !hit {
        all_ok = false;
    }
    println!("命中: {}\n", if hit { "✅" } else { "❌" });

    println!("{}", if all_ok { "全部层均有效 ✅" } else { "存在失效层 ❌" });
    if !all_ok {
        std::process::exit(1);
    }
}

fn load() -> Result<Vec<Corpus>, Box<dyn std::error::Error>> {
    let dir = std::path::Path::new("test/corpus/l1");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let p = entry?.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let s = std::fs::read_to_string(&p)?;
        out.push(serde_json::from_str(&s)?);
    }
    Ok(out)
}
