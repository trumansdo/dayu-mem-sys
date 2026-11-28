//! `corpus-gen` 命令行入口。
//!
//! 只做编排：解析参数 → 逐条生成 → 校验 → 写盘 → 打报告。
//! 生成逻辑全在 lib 侧，便于测试。

use anyhow::{bail, Context, Result};
use corpus_gen::fill::{emit, Filler, LlmFiller, NoopFiller};
use corpus_gen::recipe::{plan_for, TurnSpec};
use corpus_gen::scenario::{scenarios_of, Scenario};
use corpus_gen::schema::{Corpus, Domain, TestGroup};
use corpus_gen::skeleton::{instantiate, pick_foreign};
use corpus_gen::validate::{validate_all, Level};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;

/// 命令行参数。
struct Args {
    /// 每个 (领域, 组) 生成多少条
    count: usize,
    domain: Option<Domain>,
    group: Option<TestGroup>,
    out: PathBuf,
    /// 启用 LLM 改写
    llm: bool,
    /// 只校验不写盘
    dry_run: bool,
    /// 只打印统计
    stat: bool,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut a = Args {
            count: 1,
            domain: None,
            group: None,
            out: PathBuf::from("corpora"),
            llm: false,
            dry_run: false,
            stat: false,
        };
        let mut it = std::env::args().skip(1);
        while let Some(k) = it.next() {
            match k.as_str() {
                "--count" => {
                    let v = it.next().context("--count 缺参数")?;
                    a.count = v.parse().with_context(|| format!("--count {v} 不是数字"))?;
                }
                "--domain" => {
                    let v = it.next().context("--domain 缺参数")?;
                    // `Domain::from_str` 返回 `Result<_, String>`，`?` 不能直接转 anyhow
                    a.domain = Some(Domain::from_str(&v).map_err(anyhow::Error::msg)?);
                }
                "--group" => {
                    let v = it.next().context("--group 缺参数")?;
                    a.group = Some(TestGroup::from_str(&v).map_err(anyhow::Error::msg)?);
                }
                "--out" => a.out = PathBuf::from(it.next().context("--out 缺参数")?),
                "--llm" => a.llm = true,
                "--dry-run" => a.dry_run = true,
                "--stat" => a.stat = true,
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                other => bail!("未知参数 `{other}`，用 --help 查看用法"),
            }
        }
        if a.count == 0 {
            bail!("--count 必须 ≥ 1");
        }
        Ok(a)
    }
}

fn print_help() {
    println!(
        "\
corpus-gen — 大禹测试语料生成

用法:
  corpus-gen [选项]

选项:
  --count <N>       每个 (领域, 组) 生成 N 条，默认 1
  --domain <D>      只生成该领域: engineering|medical|legal|finance|daily|science
  --group <G>       只生成该组: T1|T2|T3|T4|T5|T6
  --out <DIR>       输出目录，默认 corpora
  --llm             启用 LLM 改写（需 CORPUS_LLM_ENDPOINT / CORPUS_LLM_MODEL）
  --dry-run         只校验，不写盘
  --stat            只打印统计，不写盘
  -h, --help        显示本帮助

退出码:
  0  全部通过
  1  参数错误
  2  校验失败（已写盘的语料仍保留，便于排查）
"
    );
}

fn main() -> Result<()> {
    let args = Args::parse()?;

    let domains: Vec<Domain> = match args.domain {
        Some(d) => vec![d],
        None => Domain::ALL.to_vec(),
    };
    let groups: Vec<TestGroup> = match args.group {
        Some(g) => vec![g],
        None => TestGroup::ALL.to_vec(),
    };

    let filler: Box<dyn Filler> = if args.llm {
        Box::new(LlmFiller::from_env()?)
    } else {
        Box::new(NoopFiller)
    };

    let mut corpora: Vec<Corpus> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for d in &domains {
        for g in &groups {
            let plan = plan_for(*g);
            let needs_foreign = plan
                .turns
                .iter()
                .any(|t| matches!(t, TurnSpec::Foreign(_)));
            let pool: Vec<&Scenario> = scenarios_of(*d).collect();
            if pool.is_empty() {
                bail!("领域 {d} 没有场景定义");
            }

            for seq in 1..=args.count {
                // 轮流取场景，保证同一 (领域, 组) 内场景多样
                let main = pool[(seq - 1) % pool.len()];
                let foreign = if needs_foreign {
                    pick_foreign(main, *g, seq as u64 * 7919)
                } else {
                    None
                };

                let id = format!("{}-{}-{:03}", d.prefix(), g.as_str(), seq);
                let mut sk = instantiate(&id, main, foreign, &plan);
                if let Err(e) = filler.fill(&mut sk) {
                    failures.push(format!("{id}: 填充失败 {e}"));
                    continue;
                }
                corpora.push(emit(&sk));
            }
        }
    }

    // 全量校验（含 L4 配额）
    let issues = validate_all(&corpora);
    let hard: Vec<_> = issues.iter().filter(|i| i.level != Level::Quota).collect();
    let soft: Vec<_> = issues.iter().filter(|i| i.level == Level::Quota).collect();

    print_report(&corpora, &soft, &hard);

    if !hard.is_empty() {
        failures.extend(hard.iter().map(|i| i.to_string()));
    }

    if !failures.is_empty() {
        eprintln!("\n=== 失败 {} 项 ===", failures.len());
        for f in failures.iter().take(50) {
            eprintln!("  {f}");
        }
        if failures.len() > 50 {
            eprintln!("  ... 还有 {} 项", failures.len() - 50);
        }
        // 仍然写盘，便于排查
        if !args.dry_run && !args.stat {
            write_all(&args.out, &corpora)?;
        }
        std::process::exit(2);
    }

    if args.dry_run || args.stat {
        println!("\n[dry-run] 未写盘");
        return Ok(());
    }

    write_all(&args.out, &corpora)?;
    Ok(())
}

fn write_all(dir: &PathBuf, corpora: &[Corpus]) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("创建 {}", dir.display()))?;
    for c in corpora {
        let path = dir.join(format!("{}.json", c.corpus_id));
        let s = serde_json::to_string_pretty(c).context("序列化")?;
        std::fs::write(&path, s).with_context(|| format!("写入 {}", path.display()))?;
    }
    println!("\n[write] {} 条 → {}", corpora.len(), dir.display());
    Ok(())
}

fn print_report(corpora: &[Corpus], soft: &[&corpus_gen::validate::Issue], hard: &[&corpus_gen::validate::Issue]) {
    // 按 (领域, 组) 分组统计
    let mut by: BTreeMap<(String, String), usize> = BTreeMap::new();
    for c in corpora {
        *by.entry((c.domain.to_string(), c.test_group.to_string()))
            .or_insert(0) += 1;
    }

    println!("{:<14} {:<4} {:>4}", "领域", "组", "条数");
    println!("{}", "-".repeat(26));
    for ((d, g), n) in &by {
        println!("{d:<14} {g:<4} {n:>4}");
    }
    println!("{:<14} {:<4} {:>4}", "合计", "", corpora.len());

    // evidence 长度分布（判断裁剪是否生效）
    let mut lens: Vec<usize> = corpora
        .iter()
        .flat_map(|c| c.probe.expected_recall.iter())
        .map(|e| e.evidence.chars().count())
        .collect();
    lens.sort_unstable();
    if !lens.is_empty() {
        let p = |q: f64| lens[((lens.len() - 1) as f64 * q) as usize];
        println!(
            "\nevidence 字符数: min={} p25={} p50={} p75={} max={}",
            lens[0],
            p(0.25),
            p(0.5),
            p(0.75),
            lens[lens.len() - 1]
        );
    }

    println!("\n=== 校验 ===");
    println!("  L1–L3b 硬错误（panic）: {}", hard.len());
    println!("  L4–L6 提示（不阻断）: {}", soft.len());

    if !soft.is_empty() {
        println!("\n--- L4–L6 提示（不影响写盘）---");
        for i in soft.iter().take(20) {
            println!("  {i}");
        }
        if soft.len() > 20 {
            println!("  ... 还有 {} 条", soft.len() - 20);
        }
    }
}
