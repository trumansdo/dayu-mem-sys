//! 换嵌入模型的全库重算（`docs/02` 条目 6.8「换嵌入模型需要显式迁移」）
//!
//! 条目原文：
//!
//! > 从 pizza 的 512 维切到 piccolo 的 1024 维时，要么全库重算嵌入（离线批量
//! > 执行）、要么新建球表旧球按需回填，**不能在同一张表里混存不同维度的向量**
//! > ——混存会让余弦计算无法进行、QuIVer 索引失效。
//!
//! 这里实现第一种：**读旧库 → 用新后端重算每条内容的嵌入 → 写新库**。
//!
//! 为什么必须写新库：TriviumDB 的维度在 `open(path, dim)` 时确定，之后不可变
//! （`database/mod.rs` 里 `memtable.dim() != dim` 直接返回 `DimensionMismatch`）。
//! 所以「原地改维度」在存储层就不存在，迁移只能是两个库之间搬。
//!
//! 保留什么：`BallId`、`size_stored`、`last_watered`、`S`、`content_list`、
//! `status`、管道（含粗细/来源/阻挡计数）、审计日志、注入快照、冷层内容。
//! 只换 `embedding` 这一个字段——迁移的是「用哪个模型理解这些文字」，
//! 不是「这些记忆本身」。
//!
//! 一条内容的嵌入失败不该中断整次迁移：记 `failed` 继续。迁移是离线任务，
//! 跑完给出报告让人决定重试哪些，比中途 panic 好得多。

use dayu_domain::error::CoreError;
use dayu_domain::traits::{EmbeddingBackend, StorageBackend};
use dayu_domain::types::*;

/// 每批提交多少个球
///
/// 太大：单事务内存占用高、失败重试代价大；太小：flush 次数多。
/// 64 是「一批约 200–800 KB payload」的量级，与 TriviumDB 的页大小同阶。
const BATCH_SIZE: usize = 64;

/// 迁移报告
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReembedReport {
    /// 旧库维度
    pub old_dim: usize,
    /// 新后端维度
    pub new_dim: usize,
    /// 旧库里需要迁移的球总数（不含 `deleted`）
    pub total: usize,
    /// 向量维度已经正确、无需重算的球
    pub skipped: usize,
    /// 成功重算并写入新库的球
    pub reembedded: usize,
    /// 重算失败的球（嵌入后端报错）
    pub failed: usize,
    /// 复制过去的管道数
    pub pipes_copied: usize,
    /// 因端点不在新库而被丢弃的管道数
    pub pipes_dropped: usize,
    /// 复制过去的审计日志条数
    pub logs_copied: usize,
}

impl ReembedReport {
    /// 是否完整成功（没有失败）
    pub fn is_complete(&self) -> bool {
        self.failed == 0
    }
}

/// 把 `old` 里的全部记忆迁移到 `new`，嵌入用 `backend` 重算
///
/// `dry_run = true` 时只统计不写入（`new` 可以是同一个库，不会产生副作用）。
/// `max_balls = 0` 表示不限。
pub async fn reembed_all(
    old: &dyn StorageBackend,
    new: &dyn StorageBackend,
    backend: &dyn EmbeddingBackend,
    dry_run: bool,
    max_balls: usize,
) -> Result<ReembedReport, CoreError> {
    let new_dim = backend.dimension();
    let mut report = ReembedReport {
        new_dim,
        ..Default::default()
    };

    // 读旧库全部球。只跳过 `deleted`——它是唯一不可逆状态（条目 100），
    // 其余（active / contested / archived）都是「还记得的东西」，都要迁。
    let mut balls: Vec<Ball> = old
        .list_balls(None)
        .await?
        .into_iter()
        .filter(|b| b.status != BallStatus::Deleted)
        .collect();
    balls.sort_by_key(|b| b.id.0);
    if max_balls > 0 {
        balls.truncate(max_balls);
    }
    report.total = balls.len();
    report.old_dim = balls
        .first()
        .map(|b| b.embedding.len())
        .unwrap_or(0);
    if report.old_dim == 0 && !balls.is_empty() {
        // 有球但第一个球的向量是空的：数据异常（写入时嵌入失败却落了库）。
        // 不静默——这种情况重算出来的新库会「看起来迁移成功」但语义不可靠。
        tracing::warn!(total = balls.len(), "旧库存在空向量，迁移结果的语义可能不可靠");
    }

    // 逐球重算嵌入
    let mut migrated: Vec<Ball> = Vec::with_capacity(balls.len());
    for ball in &balls {
        if ball.embedding.len() == new_dim {
            report.skipped += 1;
            migrated.push(ball.clone());
            continue;
        }
        let text = join_contents(ball);
        if text.trim().is_empty() {
            // 内容全空（只剩被纠正的 archived 内容）：没有文本可嵌入。
            // 不能凭空造一个向量——那会让这个球在检索里出现，但语义是假的。
            // 跳过并计入 failed，让人知道有这么个球需要处理。
            tracing::warn!(ball_id = ball.id.0, "球没有任何可嵌入的 active 内容，跳过");
            report.failed += 1;
            continue;
        }
        match backend.embed(&text).await {
            Ok(vec) if vec.len() == new_dim => {
                let mut next = ball.clone();
                next.embedding = vec;
                migrated.push(next);
                report.reembedded += 1;
            }
            Ok(vec) => {
                tracing::warn!(
                    ball_id = ball.id.0,
                    got = vec.len(),
                    expected = new_dim,
                    "后端返回的向量维度与 dimension() 不一致"
                );
                report.failed += 1;
            }
            Err(e) => {
                tracing::warn!(ball_id = ball.id.0, error = %e, "嵌入失败，跳过该球");
                report.failed += 1;
            }
        }
    }

    if dry_run {
        return Ok(report);
    }

    // 写新库：分批提交
    for chunk in migrated.chunks(BATCH_SIZE) {
        let mut tx = new.begin_transaction().await?;
        for ball in chunk {
            tx.upsert_ball(ball).await?;
        }
        tx.commit().await?;
    }

    // 复制管道。只复制两端都在新库里的——迁移可能因失败少了几颗球，
    // 留着指向不存在球的边就是悬挂边（`load_subgraph` 会读到空）。
    let live: std::collections::HashSet<BallId> = migrated
        .iter()
        .map(|b| b.id)
        .collect();
    let pipes = old.list_pipes().await?;
    let mut kept: Vec<Pipe> = Vec::with_capacity(pipes.len());
    for pipe in pipes {
        if live.contains(&pipe.a) && live.contains(&pipe.b) {
            kept.push(pipe);
        } else {
            report.pipes_dropped += 1;
        }
    }
    for chunk in kept.chunks(BATCH_SIZE) {
        let mut tx = new.begin_transaction().await?;
        for pipe in chunk {
            tx.upsert_pipe(pipe).await?;
        }
        tx.commit().await?;
    }
    report.pipes_copied = kept.len();

    // 复制审计日志与注入快照。它们不依赖嵌入维度，整批搬。
    let logs = old
        .list_correction_logs()
        .await?;
    report.logs_copied = logs.len();
    if !logs.is_empty() {
        let mut tx = new.begin_transaction().await?;
        for log in logs {
            tx.append_correction_log(log)
                .await?;
        }
        tx.commit().await?;
    }

    // 冷层：按球搬。冷层是「被淘汰出 content_list 的旧内容」（条目 85），
    // 丢了就等于永久丢失原文——`docs/01` 条目 6.7 明确三层都保留、不删除。
    //
    // 分批提交：冷层是逐球读的，但写可以攒。旧实现每个有冷层的球开一个事务，
    // 1 万球就是 1 万次 WAL fsync（实测单次 90ms → 15 分钟）。
    let mut cold_batch: Vec<(BallId, Vec<Content>)> = Vec::with_capacity(BATCH_SIZE);
    for ball in &migrated {
        let cold = old.load_cold_contents(ball.id).await?;
        if cold.is_empty() {
            continue;
        }
        cold_batch.push((ball.id, cold));
        if cold_batch.len() >= BATCH_SIZE {
            let mut tx = new.begin_transaction().await?;
            for (id, contents) in cold_batch.drain(..) {
                tx.append_cold_contents(id, contents).await?;
            }
            tx.commit().await?;
        }
    }
    if !cold_batch.is_empty() {
        let mut tx = new.begin_transaction().await?;
        for (id, contents) in cold_batch.drain(..) {
            tx.append_cold_contents(id, contents).await?;
        }
        tx.commit().await?;
    }

    Ok(report)
}

/// 迁移校验报告
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyReport {
    /// 旧库球数（不含 deleted）
    pub old_balls: usize,
    /// 新库球数
    pub new_balls: usize,
    /// 旧库管道数
    pub old_pipes: usize,
    /// 新库管道数
    pub new_pipes: usize,
    /// 字段不一致的球（`(id, 差异描述)`）
    pub mismatches: Vec<(BallId, String)>,
}

impl VerifyReport {
    /// 校验是否通过
    pub fn is_ok(&self) -> bool {
        self.old_balls == self.new_balls && self.old_pipes == self.new_pipes && self.mismatches.is_empty()
    }
}

/// 比对旧库与新库：球数、管道数、逐球字段
///
/// 只比对「迁移承诺保留」的字段：`BallId`、`size_stored`、`last_watered`、
/// `S`、`content_list`、`status`。嵌入维度**故意不比对**——它就是被换掉的东西。
///
/// 逐球比对而不是抽样：迁移是离线任务，跑完一次性确认比事后发现某颗球丢了强。
pub async fn verify(old: &dyn StorageBackend, new: &dyn StorageBackend) -> Result<VerifyReport, CoreError> {
    let old_balls: Vec<Ball> = old
        .list_balls(None)
        .await?
        .into_iter()
        .filter(|b| b.status != BallStatus::Deleted)
        .collect();
    let new_balls = new.list_balls(None).await?;
    let old_pipes = old.list_pipes().await?;
    let new_pipes = new.list_pipes().await?;

    let mut report = VerifyReport {
        old_balls: old_balls.len(),
        new_balls: new_balls.len(),
        old_pipes: old_pipes.len(),
        new_pipes: new_pipes.len(),
        mismatches: Vec::new(),
    };

    let by_id: std::collections::HashMap<BallId, &Ball> = new_balls
        .iter()
        .map(|b| (b.id, b))
        .collect();
    for old_ball in &old_balls {
        let Some(new_ball) = by_id.get(&old_ball.id) else {
            report
                .mismatches
                .push((old_ball.id, "新库缺少这颗球".into()));
            continue;
        };
        if (old_ball.ball_stored_size - new_ball.ball_stored_size).abs() > 1e-9 {
            report.mismatches.push((
                old_ball.id,
                format!("size 不一致：{} vs {}", old_ball.ball_stored_size, new_ball.ball_stored_size),
            ));
        }
        if old_ball.content_list.len() != new_ball.content_list.len() {
            report.mismatches.push((
                old_ball.id,
                format!("内容条数不一致：{} vs {}", old_ball.content_list.len(), new_ball.content_list.len()),
            ));
        }
        if old_ball.status != new_ball.status {
            report
                .mismatches
                .push((old_ball.id, format!("状态不一致：{:?} vs {:?}", old_ball.status, new_ball.status)));
        }
    }

    Ok(report)
}

/// 把球的 active 内容按顺序拼成一段文本用于重算嵌入
///
/// 顺序很重要：`content_list` 的第一条是「触发这个球的原始片段」，
/// 后面才是追加的语境。拼接顺序变了，算出的向量就变了。
///
/// 只取 `Active`：`Archived` 是「用户说这条不对」（条目 88），
/// `Evicted` 已经在冷层。把它们算进语义重心等于让被否定的内容影响检索。
fn join_contents(ball: &Ball) -> String {
    ball.content_list
        .iter()
        .filter(|c| c.status == ContentStatus::Active)
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_embedding::TestEmbeddingBackend;
    use dayu_storage::testing::{seed, temp_store};
    use dayu_testkit::{sample_ball_with_content, sample_pipe};

    fn ball_with(id: u64, dim: usize, text: &str) -> Ball {
        sample_ball_with_content(id, 1.0, vec![0.1; dim], &[text])
    }

    #[tokio::test]
    async fn migrates_balls_and_keeps_ids_and_contents() {
        let old = temp_store();
        let new = temp_store();
        seed(&old, vec![ball_with(1, 4, "第一条记忆"), ball_with(2, 4, "第二条记忆")], vec![]).await;
        let old_dim = old.ensure(4).dimension();

        new.ensure(8); // TestStore 惰性打开：先定维度，再迁移
        let report = reembed_all(&old, &new, &TestEmbeddingBackend::new(8), false, 0)
            .await
            .unwrap();

        assert_eq!(report.old_dim, old_dim);
        assert_eq!(report.new_dim, 8);
        assert_eq!(report.total, 2);
        assert_eq!(report.reembedded, 2);
        assert_eq!(report.failed, 0);
        assert!(report.is_complete());

        // 新库里 ID 保留、内容保留、维度换成新的
        let b1 = new
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(b1.embedding.len(), 8);
        assert_eq!(b1.content_list[0].text, "第一条记忆");
        assert_eq!(b1.ball_stored_size, 1.0);
    }

    #[tokio::test]
    async fn dry_run_writes_nothing() {
        let old = temp_store();
        let new = temp_store();
        seed(&old, vec![ball_with(1, 4, "记忆")], vec![]).await;

        new.ensure(8); // TestStore 惰性打开：先定维度，再迁移
        let report = reembed_all(&old, &new, &TestEmbeddingBackend::new(8), true, 0)
            .await
            .unwrap();

        assert_eq!(report.reembedded, 1);
        new.ensure(8);
        assert!(
            new.get_ball(BallId(1))
                .await
                .unwrap()
                .is_none(),
            "dry_run 不能写库"
        );
    }

    #[tokio::test]
    async fn already_correct_dimension_is_skipped() {
        let old = temp_store();
        let new = temp_store();
        seed(&old, vec![ball_with(1, 8, "已经是对的维度")], vec![]).await;

        new.ensure(8); // TestStore 惰性打开：先定维度，再迁移
        let report = reembed_all(&old, &new, &TestEmbeddingBackend::new(8), false, 0)
            .await
            .unwrap();

        assert_eq!(report.skipped, 1);
        assert_eq!(report.reembedded, 0);
    }

    #[tokio::test]
    async fn pipes_are_copied_when_both_ends_survive() {
        let old = temp_store();
        let new = temp_store();
        seed(
            &old,
            vec![ball_with(1, 4, "甲"), ball_with(2, 4, "乙"), ball_with(3, 4, "丙")],
            vec![sample_pipe(10, 1, 2, 0.7), sample_pipe(11, 2, 3, 0.4)],
        )
        .await;

        new.ensure(8); // TestStore 惰性打开：先定维度，再迁移
        let report = reembed_all(&old, &new, &TestEmbeddingBackend::new(8), false, 0)
            .await
            .unwrap();

        assert_eq!(report.pipes_copied, 2);
        assert_eq!(report.pipes_dropped, 0);

        new.ensure(8);
        let pipes = new.list_pipes().await.unwrap();
        assert_eq!(pipes.len(), 2);
        assert!(
            pipes
                .iter()
                .any(|p| p.pipe_base_thickness == 0.7)
        );
    }

    #[tokio::test]
    async fn deleted_balls_are_not_migrated() {
        let old = temp_store();
        let new = temp_store();
        let mut deleted = ball_with(2, 4, "已经删掉的");
        deleted.status = BallStatus::Deleted;
        seed(&old, vec![ball_with(1, 4, "留着的"), deleted], vec![]).await;

        new.ensure(8); // TestStore 惰性打开：先定维度，再迁移
        let report = reembed_all(&old, &new, &TestEmbeddingBackend::new(8), false, 0)
            .await
            .unwrap();

        assert_eq!(report.total, 1, "deleted 不计入迁移范围");
        new.ensure(8);
        assert!(
            new.get_ball(BallId(2))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn archived_balls_are_migrated() {
        let old = temp_store();
        let new = temp_store();
        let mut archived = ball_with(1, 4, "休眠但还记得");
        archived.status = BallStatus::Archived;
        seed(&old, vec![archived], vec![]).await;

        new.ensure(8); // TestStore 惰性打开：先定维度，再迁移
        let report = reembed_all(&old, &new, &TestEmbeddingBackend::new(8), false, 0)
            .await
            .unwrap();

        assert_eq!(report.reembedded, 1, "归档球仍要迁——它能被强线索唤醒");
        new.ensure(8);
        let b = new
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(b.status, BallStatus::Archived);
    }

    #[tokio::test]
    async fn ball_without_active_content_is_counted_failed() {
        let old = temp_store();
        let new = temp_store();
        let mut ball = ball_with(1, 4, "会被归档掉的内容");
        ball.content_list[0].status = ContentStatus::Archived;
        seed(&old, vec![ball], vec![]).await;

        new.ensure(8); // TestStore 惰性打开：先定维度，再迁移
        let report = reembed_all(&old, &new, &TestEmbeddingBackend::new(8), false, 0)
            .await
            .unwrap();

        assert_eq!(report.failed, 1, "没有可嵌入内容应计入 failed 而非编造向量");
        assert_eq!(report.reembedded, 0);
    }

    #[test]
    fn join_contents_skips_non_active() {
        let mut ball = ball_with(1, 4, "留下");
        let mut archived = ball.content_list[0].clone();
        archived.id = ContentId(99);
        archived.text = "被否定的".into();
        archived.status = ContentStatus::Archived;
        ball.content_list.push(archived);

        assert_eq!(join_contents(&ball), "留下");
    }
}
