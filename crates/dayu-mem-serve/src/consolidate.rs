//! 离线巩固的定时调度（`docs/03` §22、条目 165）
//!
//! 部署形态：`dayu-mem-serve` 常驻进程自己按间隔跑，不依赖任何 agent 客户端活着。
//!
//! 为什么不是「挂在 pi-agent / dsh 里」：
//! - 两个客户端同时开着时，谁跑？都跑就是双写
//! - 用户关掉编辑器 = 巩固停止，记忆会无限积压
//! - 「离线巩固」这个说法本身就假定「有一个时刻没有用户在用」
//!
//! 顺序有依赖，不能随便换：
//!
//! ```text
//! merge → split → similarity → archive
//! ```
//!
//! - **merge 在前**：合并会造出「内容混在一起」的球，正好是 split 要处理的
//! - **split 在 merge 后**：先拆再合等于白拆
//! - **similarity 在 split 后**：分裂出的新球是孤岛，需要补边
//! - **archive 最后**：前面几步会改变 `last_watered` / `size`，归档判据要用最终值
//!
//! 与在线路径的关系：巩固会写库、让 `graph_version` 跳变，正在进行的 recall
//! 结算会检测到并重算。所以只在「空闲」时跑——`idle_secs` 内没有任何请求。

use std::sync::Arc;
use std::time::Duration;

use crate::state::Registry;

/// 一轮巩固的报告
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoundReport {
    /// 处理的 profile 数
    pub profiles: usize,
    /// 跳过的 profile 数（被截断，下一轮继续）
    pub skipped: usize,
    /// 本轮合并掉的球数
    pub merged: usize,
    /// 本轮分裂出的球数
    pub split: usize,
    /// 本轮补的边数
    pub pipes_added: usize,
    /// 本轮归档的球数
    pub archived: usize,
    /// 是否有 profile 出错（不阻断其余）
    pub errors: usize,
}

/// 启动定时巩固任务
///
/// `enabled = false` 时返回 `None`，调用方不 spawn——评测场景下
/// profile 数 = 样本数，一轮遍历会把评测拖慢。
pub fn spawn(reg: Arc<Registry>) -> Option<tokio::task::JoinHandle<()>> {
    let cfg = reg
        .consolidation_config()
        .clone();
    if !cfg.enabled {
        tracing::info!("离线巩固调度未启用（consolidation.enabled = false）");
        return None;
    }

    tracing::info!(
        interval_s = cfg.interval_secs,
        idle_s = cfg.idle_secs,
        max_ns = cfg.max_profiles_per_round,
        dry_run = cfg.dry_run,
        "离线巩固调度已启动"
    );

    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(cfg.interval_secs.max(60)));
        // 第一次 tick 立即触发：跳过它，等满一个间隔
        ticker.tick().await;

        loop {
            ticker.tick().await;

            if !reg.is_idle(cfg.idle_secs) {
                tracing::debug!(idle_s = reg.idle_secs(), "有请求在进行，跳过本轮巩固");
                continue;
            }

            match run_round(&reg).await {
                Ok(report) => {
                    tracing::info!(
                        profiles = report.profiles,
                        skipped = report.skipped,
                        merged = report.merged,
                        split = report.split,
                        pipes_added = report.pipes_added,
                        archived = report.archived,
                        errors = report.errors,
                        "离线巩固完成"
                    );
                }
                Err(e) => tracing::warn!(error = %e, "离线巩固整轮失败"),
            }
        }
    }))
}

/// 跑一轮：对每个 profile 依次做四步
pub async fn run_round(reg: &Registry) -> anyhow::Result<RoundReport> {
    let cfg = reg
        .consolidation_config()
        .clone();
    let names: Vec<String> = reg.profile_names();
    let limit = cfg
        .max_profiles_per_round
        .max(1);

    let mut report = RoundReport {
        skipped: names
            .len()
            .saturating_sub(limit),
        ..Default::default()
    };

    for name in names.iter().take(limit) {
        let st = match reg.state(name).await {
            Ok(st) => st,
            Err(e) => {
                tracing::warn!(profile = %name, error = %e, "取 profile 失败，跳过");
                report.errors += 1;
                continue;
            }
        };
        report.profiles += 1;

        // 1. 合并（条目 62）
        match st
            .core
            .merge_sweep(&st.storage)
            .await
        {
            Ok(r) => report.merged += r.balls_removed,
            Err(e) => {
                tracing::warn!(profile = %name, error = %e, "合并失败");
                report.errors += 1;
            }
        }

        // 2. 分裂（条目 63）
        match st
            .core
            .split_sweep(&st.storage, None)
            .await
        {
            Ok(r) => report.split += r.new_balls,
            Err(e) => {
                tracing::warn!(profile = %name, error = %e, "分裂失败");
                report.errors += 1;
            }
        }

        // 3. 离线相似补边（条目 35③）
        match st
            .core
            .similarity_sweep(&st.storage)
            .await
        {
            Ok(r) => report.pipes_added += r.created,
            Err(e) => {
                tracing::warn!(profile = %name, error = %e, "补边失败");
                report.errors += 1;
            }
        }

        // 4. 归档（球 + 管道，条目 43/68）
        match st
            .core
            .archive_sweep(&st.storage)
            .await
        {
            Ok(r) => report.archived += r.archived,
            Err(e) => {
                tracing::warn!(profile = %name, error = %e, "归档失败");
                report.errors += 1;
            }
        }
    }

    Ok(report)
}

/// 手动触发一轮（集成测试 / 运维手动巩固用）
#[allow(dead_code)]
pub async fn run_once(reg: &Registry) -> anyhow::Result<RoundReport> {
    run_round(reg).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_domain::traits::StorageBackend;
    use dayu_domain::types::{Config, Content, ContentEncoding, ContentId, ContentStatus, TurnId};

    fn registry(enabled: bool) -> (Arc<Registry>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.consolidation.enabled = enabled;
        config.merge.offline_max_merges = 10;
        config.split.min_contents = 5;
        let backend = Arc::new(dayu_embedding::TestEmbeddingBackend::new(8));
        let reg = Arc::new(Registry::new(Arc::new(config), backend, dir.path().join("s"), None).unwrap());
        (reg, dir)
    }

    async fn seed_ns(reg: &Registry, ns: &str, n: usize) {
        let st = reg.state(ns).await.unwrap();
        let mut tx = st
            .storage
            .begin_transaction()
            .await
            .unwrap();
        for i in 0..n {
            let mut b = dayu_testkit::sample_ball(i as u64, 1.0, vec![0.5; 8]);
            b.content_list = vec![Content {
                id: ContentId(i as u64),
                text: format!("记忆{i}"),
                encoding: ContentEncoding::Raw,
                source: TurnId(format!("t{i}")),
                injected_count: 0,
                status: ContentStatus::Active,
                created_at: Some(chrono::Utc::now()),
            }];
            tx.upsert_ball(&b)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
    }

    /// 一轮巩固能把四个 sweep 都跑一遍，不 panic、不报错
    #[tokio::test]
    async fn run_round_visits_open_profiles() {
        let (reg, _dir) = registry(true);
        seed_ns(&reg, "ns-a", 3).await;
        seed_ns(&reg, "ns-b", 2).await;

        let report = run_round(&reg).await.unwrap();
        assert_eq!(report.profiles, 2, "两个已打开的 profile 都要处理");
        assert_eq!(report.errors, 0, "四个 sweep 都不该报错");
        assert_eq!(report.skipped, 0);
    }

    /// 超过 `max_profiles_per_round` 时截断，剩下的下一轮继续
    #[tokio::test]
    async fn run_round_truncates_to_limit() {
        let (reg, _dir) = registry(true);
        for ns in ["a", "b", "c"] {
            seed_ns(&reg, ns, 1).await;
        }
        // 上限改成 2
        let mut config = Config::default();
        config.consolidation.enabled = true;
        config
            .consolidation
            .max_profiles_per_round = 2;
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(dayu_embedding::TestEmbeddingBackend::new(8));
        let reg2 = Arc::new(Registry::new(Arc::new(config), backend, dir.path().join("s"), None).unwrap());
        for ns in ["a", "b", "c"] {
            seed_ns(&reg2, ns, 1).await;
        }

        let report = run_round(&reg2).await.unwrap();
        assert_eq!(report.profiles, 2);
        assert_eq!(report.skipped, 1);
    }

    /// 未启用时不 spawn
    #[tokio::test]
    async fn spawn_returns_none_when_disabled() {
        let (reg, _dir) = registry(false);
        assert!(spawn(reg).is_none(), "enabled=false 时不该起任务");
    }

    /// `touch` 会重置空闲计时
    #[tokio::test]
    async fn touch_resets_idle() {
        let (reg, _dir) = registry(true);
        assert!(reg.is_idle(0), "刚建好，空闲 0 秒即满足阈值 0");
        reg.touch();
        assert!(!reg.is_idle(60), "刚 touch 过，不该算空闲 60 秒");
    }
}
