//! 连通性冒烟：配置能解析、库能开、一次完整链路能跑通，且有断言
//!
//! 这是**部署守门员**：验的不是召回质量，是「装没装对」。失败即红，可进 CI。
//!
//! 与 `smoke.rs` 的分工：`smoke.rs` 在长期库上验统计不变量（球数单调、
//! 无孤儿管道），`probe` 在干净库里验「这条链路活着」。

use anyhow::Result;

use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;

/// 单次 recall 的耗时上限。放宽到 30s 是有意的：http profile 会打远程嵌入，
/// 网络抖动不该让部署守门员变红；但真挂住（比如 dll 版本不符死循环）必须暴露。
const RECALL_TIMEOUT_MS: u64 = 30_000;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile = arg_value(args, "--profile").unwrap_or_else(|| "onnx".to_string());
    let decl = ScenarioDecl::find("smoke-probe")?;
    let timer = Timer::start();
    let run = paths::new_artifact("smoke-probe", Some(&profile))?;

    let h = Harness::init(&profile, run.clone(), |_| {}, false).await?;

    // ---------- 主链路 ----------
    let text = "部署探针：用户在项目里用 pnpm 作为包管理器";
    let emb = h.embed(text).await?;
    let ball = h
        .core
        .archive_turn(&h.store, text, &emb)
        .await
        .map_err(|e| anyhow::anyhow!("建球失败: {e}"))?;

    let t0 = std::time::Instant::now();
    let out = tokio::time::timeout(
        std::time::Duration::from_millis(RECALL_TIMEOUT_MS),
        h.core.recall_with_text_qid(&h.store, "包管理器是什么", dayu_domain::types::QueryId::new()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("recall 超时（>{RECALL_TIMEOUT_MS}ms）"))?
    .map_err(|e| anyhow::anyhow!("recall 失败: {e}"))?;
    let elapsed_ms = t0.elapsed().as_millis() as u64;

    // ---------- 不变量 ----------
    let mut c = Checks::new();

    c.is_true(
        "嵌入维度非零",
        h.dim > 0,
        format!("dim = {}", h.dim),
    );
    c.is_true(
        "建球返回有效 id",
        ball.ball_id.0 > 0,
        format!("id = {}", ball.ball_id.0),
    );
    c.is_true(
        "至少注入一个块",
        !out.injection_blocks.is_empty(),
        format!("注入 {} 块", out.injection_blocks.len()),
    );
    c.is_true(
        "注入块文本非空",
        out.injection_blocks.iter().all(|b| !b.text.trim().is_empty()),
        format!("{} 块全部非空", out.injection_blocks.len()),
    );
    c.is_true(
        "recall 耗时在预算内",
        elapsed_ms <= RECALL_TIMEOUT_MS,
        format!("{elapsed_ms}ms"),
    );
    c.is_true(
        "统计快照可用",
        out.stats.token_count > 0,
        format!("{} token", out.stats.token_count),
    );

    c.print();
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Smoke,
        &timer,
        serde_json::json!({ "profile": profile, "elapsed_ms": elapsed_ms }),
        &c,
    )?;

    Ok(c.all_ok())
}

/// 从 `--key value` 形式取参数
pub fn arg_value(args: &[String], key: &str) -> Option<String> {
    let i = args.iter().position(|a| a == key)?;
    args.get(i + 1).cloned()
}

/// 从 `--key value` 取数值
pub fn arg_num<T: std::str::FromStr>(args: &[String], key: &str) -> Option<T> {
    arg_value(args, key)?.parse().ok()
}

/// 是否存在某个 flag
pub fn has_flag(args: &[String], key: &str) -> bool {
    args.iter().any(|a| a == key)
}
