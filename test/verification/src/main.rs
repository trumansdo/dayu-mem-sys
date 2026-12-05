//! dayu 测试入口
//!
//! ```text
//! cargo run -p dayu-verification -- list
//! cargo run -p dayu-verification -- info smoke-probe
//! cargo run -p dayu-verification -- smoke probe
//! cargo run -p dayu-verification -- bench scale --balls 100
//! cargo run -p dayu-verification -- eval locomo
//! cargo run -p dayu-verification -- scenario pi --input data/scenarios/pi-1-month-small.json
//! ```

use anyhow::Result;
use clap::{Parser, Subcommand};

use dayu_verification::config::{Kind, ScenarioDecl};

#[derive(Parser)]
#[command(name = "dayu-verification", about = "dayu 测试与基准", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 列出全部场景声明
    List,
    /// 查看一个场景的声明
    Info {
        /// 场景名（如 smoke-probe）
        name: String,
    },
    /// 运行冒烟场景（有断言）
    Smoke {
        /// 场景名（去掉 `smoke-` 前缀，如 probe / merge / longterm）
        name: String,
        /// 透传给场景的参数
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 运行基准场景（只产数字）
    Bench {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 运行公开基准
    Eval {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 运行场景长跑
    Scenario {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 数据与语料工具（不跑测试，只造数据/迁移）
    Tools {
        /// 子命令：corpus / gen-dataset / migrate-cache / scenario-gen / scenario-queries
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // 日志是非阻塞写入，guard 存在 `static` 里永不 drop，
    // 不显式 flush 一次，`logs/dayu.*.log` 会是 0 字节。
    let result = match cli.cmd {
        Cmd::List => cmd_list(),
        Cmd::Info { name } => cmd_info(&name),
        Cmd::Smoke { name, args } => run_kind(Kind::Smoke, &format!("smoke-{name}"), &args),
        Cmd::Bench { name, args } => run_kind(Kind::Bench, &format!("bench-{name}"), &args),
        Cmd::Eval { name, args } => run_kind(Kind::Eval, &format!("eval-{name}"), &args),
        Cmd::Scenario { name, args } => run_kind(Kind::Scenario, &format!("scenario-{name}"), &args),
        Cmd::Tools { name, args } => dayu_verification::tools::dispatch(&name, &args),
    };
    dayu_verification::logging::flush();
    result
}

fn cmd_list() -> Result<()> {
    let all = ScenarioDecl::load_all()?;
    if all.is_empty() {
        println!("（无场景声明）");
        return Ok(());
    }
    println!("{:<28} {:<10} {}", "NAME", "KIND", "DESC");
    println!("{}", "-".repeat(90));
    for (_, d) in &all {
        println!("{:<28} {:<10} {}", d.meta.name, d.meta.kind.as_str(), d.meta.desc);
    }
    println!("\n共 {} 个场景", all.len());
    Ok(())
}

fn cmd_info(name: &str) -> Result<()> {
    let d = ScenarioDecl::find(name)?;
    println!("场景：{}", d.meta.name);
    println!("类型：{}", d.meta.kind.as_str());
    println!("说明：{}", d.meta.desc);
    if let Some(p) = &d.run.profile {
        println!("配置：{}", p);
    }
    if !d.run.args.is_empty() {
        println!("参数：{}", d.run.args.join(" "));
    }
    println!(
        "断言：exit_code={} require_checks={}",
        d.assert.exit_code, d.assert.require_checks
    );
    Ok(())
}

/// 校验声明与命令一致，然后分发到具体实现
fn run_kind(expected: Kind, name: &str, args: &[String]) -> Result<()> {
    let decl = ScenarioDecl::find(name)?;
    anyhow::ensure!(
        decl.meta.kind == expected,
        "场景 `{name}` 的类型是 {}，不是 {}",
        decl.meta.kind.as_str(),
        expected.as_str()
    );

    // 场景实现按名字分发
    let ok = match decl.meta.name.as_str() {
        "smoke-probe" => block_on(dayu_verification::smoke::probe::run(args))?,
        "smoke-merge" => block_on(dayu_verification::smoke::merge_smoke::run(args))?,
        "smoke-longterm" => block_on(dayu_verification::smoke::smoke::run(args))?,
        "bench-scale" => block_on(dayu_verification::bench::scale::run(args))?,
        "bench-dedupe" => block_on(dayu_verification::bench::dedupe_threshold::run(args))?,
        "bench-merge-offline" => block_on(dayu_verification::bench::merge_offline::run(args))?,
        "bench-merge-write" => block_on(dayu_verification::bench::merge_write::run(args))?,
        "bench-sweep" => block_on(dayu_verification::bench::sweep::run(args))?,
        "bench-relevance" => block_on(dayu_verification::bench::relevance::run(args))?,
        "bench-compare" => block_on(dayu_verification::bench::offline::compare(args))?,
        "bench-relevance-rate" => block_on(dayu_verification::bench::offline::rate(args))?,
        "bench-synth-check" => block_on(dayu_verification::bench::synth_check::run(args))?,
        "bench-reinforce-check" => block_on(dayu_verification::bench::reinforce_check::run(args))?,
        "bench-tune" => block_on(dayu_verification::bench::tune::run(args))?,
        "bench-scale-density" => block_on(dayu_verification::bench::scale_density::run(args))?,
        "bench-matrix" => block_on(dayu_verification::bench::matrix::run(args))?,
        // 与 bench-matrix 同一实现：两者都是「模型 × 配置」矩阵，
        // 区别只在输出侧重（准确率 vs 余弦分布），而 matrix 两者都输出。
        "bench-relevance-matrix" => block_on(dayu_verification::bench::matrix::run(args))?,
        "eval-run" => block_on(dayu_verification::eval::run_eval::run(args))?,
        "eval-tune" => block_on(dayu_verification::eval::tune_eval::run(args))?,
        "scenario-matrix" => block_on(dayu_verification::scenario::matrix::run(args))?,
        other => anyhow::bail!(
            "场景 `{other}` 尚未迁移到 Rust 实现。\n\
             参考 test/REFACTOR-2026-11-28.md 的迁移计划。"
        ),
    };

    anyhow::ensure!(
        ok || !decl.assert.require_checks,
        "场景 `{name}` 有断言失败（见上方 ❌）"
    );
    Ok(())
}

/// 每个场景一个独立 runtime：避免多场景串行时 runtime 状态泄漏
fn block_on<F, T>(fut: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(fut)
}
