//! 合并链路冒烟：写入端兜底、批量绕过、sweep 收敛
//!
//! 对应 `code/smoke/merge-smoke.cjs`。验证四件事：
//!
//! 1. **写入端兜底**：同义改写三次只产生一个球，`size` 累加强化
//! 2. **批量绕过**：`create_balls_batch` 不走兜底，强制建 N 个球
//! 3. **sweep 有效**：在人为制造的重复上能找出簇并合并
//! 4. **sweep 收敛**：第二轮不再合并、不再删球
//!
//! 第 3、4 条是回归防线——sweep 幂等性一破，生产库会被反复揉。

use anyhow::Result;

use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;

/// 写入端兜底阈值。0.9 是生产默认，测试不调它——测的就是生产配置。
const THRESHOLD: f64 = 0.9;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile = super::probe::arg_value(args, "--profile").unwrap_or_else(|| "onnx".to_string());
    let decl = ScenarioDecl::find("smoke-merge")?;
    let timer = Timer::start();
    let run = paths::new_artifact("smoke-merge", Some(&format!("{profile}-t{THRESHOLD}")))?;

    let h = Harness::init(
        &profile,
        run.clone(),
        |cfg| {
            cfg.merge.write_threshold = THRESHOLD;
        },
        false,
    )
    .await?;

    let mut c = Checks::new();

    // ---------- 1. 写入端兜底 ----------
    // 这三句是「同一事实加前缀」，余弦 ≥ 0.9 才能被写入端兜底吸收。
    // 换成三个不同措辞（"喜欢用 pnpm" / "用 pnpm 做包管理"）余弦会掉到
    // 0.85 附近，兜底不触发——那测的就不是兜底，是嵌入模型的语义泛化。
    let variants = [
        "把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了",
        "记一下：把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了",
        "我跟你讲，把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了",
    ];
    let mut ids = Vec::new();
    for text in variants {
        let emb = h.embed(text).await?;
        let out = h
            .core
            .archive_turn(&h.store, text, &emb)
            .await
            .map_err(|e| anyhow::anyhow!("建球失败: {e}"))?;
        ids.push(out.ball_id);
    }
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    c.is_true(
        "同义改写三次写入只产生一个球",
        unique.len() == 1,
        format!("ids = {:?}", ids.iter().map(|i| i.0).collect::<Vec<_>>()),
    );

    let stats1 = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    c.eq("库里球数 = 1", stats1.active_balls, 1);

    let ball = h
        .core
        .get_ball(&h.store, ids[0])
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .ok_or_else(|| anyhow::anyhow!("球 {} 不存在", ids[0].0))?;
    c.is_true(
        "三条表述都进了 content_list",
        ball.content_list.len() == 3,
        format!("实际 {}", ball.content_list.len()),
    );
    c.is_true(
        "size 累计强化 > 1.0",
        ball.ball_stored_size > 1.0,
        format!("实际 {:.3}", ball.ball_stored_size),
    );

    // ---------- 2. 不相关内容正常新建 ----------
    let before = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let other = "炖牛肉要先焯水去血沫，再小火慢炖两个小时才软烂";
    let emb = h.embed(other).await?;
    h.core
        .archive_turn(&h.store, other, &emb)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let after = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    c.eq(
        "不相关内容正常新建",
        after.active_balls,
        before.active_balls + 1,
    );

    // ---------- 3. 批量灌入绕过兜底 ----------
    // 制造 6 个语义相近但不完全相同的球：sweep 应该能把它们收拢
    // 同理：批量灌入的 6 句要能被离线 sweep（阈值 0.88）收拢，
    // 所以是同一句加不同前缀，不是六个不同措辞。
    let bulk_texts = [
        "数据库连接池的最大连接数设成 20",
        "另外：数据库连接池的最大连接数设成 20",
        "补充一下，数据库连接池的最大连接数设成 20",
        "再记一条：数据库连接池的最大连接数设成 20",
        "顺便：数据库连接池的最大连接数设成 20",
        "还有：数据库连接池的最大连接数设成 20",
    ];
    let mut batch = Vec::new();
    for t in bulk_texts {
        batch.push((t.to_string(), h.embed(t).await?, 1.0));
    }
    h.core
        .create_balls_batch(&h.store, &batch)
        .await
        .map_err(|e| anyhow::anyhow!("批量建球失败: {e}"))?;

    let bulk = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    c.eq(
        "批量灌入绕过了写入端兜底",
        bulk.active_balls,
        2 + bulk_texts.len(),
    );

    // ---------- 4. sweep 有效 ----------
    let report = h
        .core
        .merge_sweep(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("merge_sweep 失败: {e}"))?;
    let after_sweep = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;

    c.is_true(
        "sweep 扫到了球",
        report.scanned > 0,
        format!("scanned = {}", report.scanned),
    );
    c.is_true(
        "sweep 找到簇",
        report.clusters > 0,
        format!("clusters = {}", report.clusters),
    );
    c.is_true(
        "报告删除数 = 库里真实减少的球数",
        report.balls_removed == bulk.active_balls.saturating_sub(after_sweep.active_balls),
        format!(
            "报告 {}，实际 {}",
            report.balls_removed,
            bulk.active_balls.saturating_sub(after_sweep.active_balls)
        ),
    );
    c.is_true(
        "scanned ≤ 库内球数",
        report.scanned <= bulk.active_balls,
        format!("{} vs {}", report.scanned, bulk.active_balls),
    );
    c.is_true(
        "真的发生了合并",
        report.merged > 0,
        format!("实际 {}", report.merged),
    );
    // 并查集是传递的：链式传播能把无关球串成一片。32 是经验上限，
    // 超过说明相似度阈值或连通规则退化了。
    c.is_true(
        "最大簇不失控（≤ 32）",
        report.max_cluster_size <= 32,
        format!("实际 {}", report.max_cluster_size),
    );

    // ---------- 5. sweep 收敛 ----------
    let again = h
        .core
        .merge_sweep(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("第二轮 merge_sweep 失败: {e}"))?;
    c.is_true(
        "第二轮不再产生合并",
        again.merged == 0,
        format!("实际 {}", again.merged),
    );
    c.is_true(
        "第二轮不再删球",
        again.balls_removed == 0,
        format!("实际 {}", again.balls_removed),
    );

    c.print();
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Smoke,
        &timer,
        serde_json::json!({
            "profile": profile,
            "threshold": THRESHOLD,
            "report": {
                "scanned": report.scanned,
                "clusters": report.clusters,
                "merged": report.merged,
                "balls_removed": report.balls_removed,
                "max_cluster_size": report.max_cluster_size,
            },
        }),
        &c,
    )?;

    Ok(c.all_ok())
}
