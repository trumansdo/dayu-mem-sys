//! dayu-core 对外契约（crate 级集成测试）
//!
//! `DayuCore` 是插件、CLI、评测服务唯一接触的门面。单元测试能访问私有方法，
//! 改实现时它跟着一起改，因此**证明不了对外承诺**。这里只用 `pub` API。
//!
//! 覆盖 `docs/13`（球合并机制）落在门面上的三条承诺：
//! 1. `merge_sweep` 返回的报告与库的真实状态自洽
//! 2. `dry_run` 只统计、不落库
//! 3. `create_ball` 命中兜底时返回**已有球的 id**，调用方不必关心是否新建

use std::sync::Arc;

use dayu_core::DayuCore;
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::{BallId, BallStatus, Config, ContentEncoding, ContentId, ContentStatus, TurnId};
use dayu_storage::testing::{seed, temp_store};

fn core() -> DayuCore {
    DayuCore::new(
        Arc::new(Config::default()),
        Arc::new(dayu_embedding::TestEmbeddingBackend::new(8)),
    )
    .expect("[TEST] 构造 DayuCore 失败")
}

/// 三个球：A—B 余弦 0.95、B—C 余弦 0.95、A—C 余弦 0.805（低于默认 0.88）
fn transitive() -> Vec<dayu_domain::types::Ball> {
    vec![
        ball(1, 5.0, [1.0, 0.0]),
        ball(2, 3.0, [0.95, 0.3122]),
        ball(3, 2.0, [0.805, 0.593]),
    ]
}

fn ball(id: u64, size: f64, xy: [f32; 2]) -> dayu_domain::types::Ball {
    let mut b = dayu_testkit::sample_ball(id, size, xy.to_vec());
    b.content_list = vec![dayu_domain::types::Content {
        id: ContentId(id),
        text: format!("记忆{id}"),
        encoding: ContentEncoding::Raw,
        source: TurnId(format!("turn-{id}")),
        injected_count: 0,
        status: ContentStatus::Active,
    }];
    b
}

#[tokio::test]
async fn merge_sweep_report_is_consistent_with_store() {
    let store = temp_store();
    seed(&store, transitive(), vec![]).await;
    let before = store.list_balls(Some(BallStatus::Active)).await.unwrap().len();

    let report = core().merge_sweep(&store).await.unwrap();

    let after = store.list_balls(Some(BallStatus::Active)).await.unwrap().len();
    assert_eq!(report.scanned, before, "scanned 必须是扫描到的 Active 球数");
    assert_eq!(
        report.balls_removed,
        before - after,
        "报告里的删除数必须等于库里真实减少的球数"
    );
    assert_eq!(report.merged, 1, "传递相似应归为一个簇");
    assert!(!report.dry_run);
    assert!(after < before);
}

#[tokio::test]
async fn merge_sweep_dry_run_never_writes() {
    let store = temp_store();
    seed(&store, transitive(), vec![]).await;

    let mut config = Config::default();
    config.merge.dry_run = true;
    let core = DayuCore::new(
        Arc::new(config),
        Arc::new(dayu_embedding::TestEmbeddingBackend::new(8)),
    )
    .unwrap();

    let report = core.merge_sweep(&store).await.unwrap();

    assert!(report.dry_run);
    assert_eq!(report.clusters, 1, "试运行仍要统计出簇");
    assert_eq!(report.merged, 0, "试运行不能真的合并");
    assert_eq!(
        store.list_balls(None).await.unwrap().len(),
        3,
        "试运行后库里必须一个球都没少"
    );
}

#[tokio::test]
async fn create_ball_returns_existing_id_when_absorbed() {
    let store = temp_store();
    seed(&store, vec![ball(1, 8.0, [0.6, 0.6])], vec![]).await;

    let got = core()
        .create_ball(&store, "同一个意思换个说法", &[0.6; 2], 1.0)
        .await
        .unwrap();

    assert_eq!(got, BallId(1), "命中兜底时必须返回已有球的 id");
    assert_eq!(
        store.list_balls(None).await.unwrap().len(),
        1,
        "不该新建球"
    );

    let ball = store.get_ball(BallId(1)).await.unwrap().unwrap();
    assert_eq!(ball.content_list.len(), 2, "新内容要并进 content_list");
}
