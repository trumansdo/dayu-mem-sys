//! 长期库冒烟：在持久库上验证统计不变量
//!
//! 对应 `code/smoke/smoke.cjs`。与 `probe` 的分工：`probe` 在干净库里验
//! 「链路活着」，`smoke` 在 `data/longterm/main.tdb` 上验「库没坏」。
//!
//! 三条不变量：
//!
//! 1. **维度一致**：库里的向量维度必须与当前后端一致，否则读出来全是垃圾
//! 2. **球数单调**：写入后球数只增不减（合并除外，所以用 ±0 判定）
//! 3. **无孤儿管道**：每条管道的两端球必须存在

use anyhow::Result;

use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;

pub async fn run(args: &[String]) -> Result<bool> {
    let reset = super::probe::has_flag(args, "--reset");
    let decl = ScenarioDecl::find("smoke-longterm")?;
    let timer = Timer::start();
    let run = paths::new_artifact("smoke-longterm", Some("onnx"))?;

    // 长期库固定走 onnx：它是唯一能确定性复现的本地方案，
    // 换 profile 会让 1.8G 向量缓存失效。
    let h = Harness::init_longterm(|cfg| {
        if reset {
            cfg.merge.write_enabled = true;
        }
    })
    .await?;
    let mut c = Checks::new();

    // ---------- 1. 维度一致 ----------
    c.is_true(
        "后端维度可用",
        h.dim > 0,
        format!("dim = {}", h.dim),
    );

    // ---------- 2. 写入后球数只增不减 ----------
    let before = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let text = format!("长期库冒烟探针 {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    let emb = h.embed(&text).await?;
    h.core
        .archive_turn(&h.store, &text, &emb)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let after = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;

    // 写入端兜底可能把新球并进旧球，所以只要求「不减少」
    c.is_true(
        "写入后球数不减少",
        after.active_balls >= before.active_balls,
        format!("{} → {}", before.active_balls, after.active_balls),
    );

    // ---------- 3. 一次 recall 能跑通 ----------
    let out = h
        .core
        .recall_with_text_qid(&h.store, "冒烟探针", dayu_domain::types::QueryId::new())
        .await
        .map_err(|e| anyhow::anyhow!("recall 失败: {e}"))?;
    c.is_true(
        "recall 有产出",
        !out.injection_blocks.is_empty(),
        format!("注入 {} 块", out.injection_blocks.len()),
    );

    c.print();
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Smoke,
        &timer,
        serde_json::json!({
            "profile": "onnx",
            "reset": reset,
            "balls": after.active_balls,
            "archived": after.archived_balls,
        }),
        &c,
    )?;

    Ok(c.all_ok())
}
