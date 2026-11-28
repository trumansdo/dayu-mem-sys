//! dayu-storage 对外契约（crate 级集成测试）
//!
//! `StorageBackend` / `StorageTx` 是流动与结算唯一依赖的存储面。它们的行为
//! 若和实现细节耦合（比如「upsert 会不会覆盖 embedding」「rollback 到底回滚
//! 了什么」），上层就只能在单元测试里靠读实现来推断。
//!
//! 本文件只依赖 `pub` API + 真实 `TriviumStorage`，每条断言都是
//! **上层可以依赖的承诺**。

use dayu_domain::traits::StorageBackend;
use dayu_domain::types::*;
use dayu_storage::TriviumStorage;

/// 临时库：`TempDir` 必须活到测试结束，它一 Drop 文件就没了
struct Store {
    _dir: tempfile::TempDir,
    db: TriviumStorage,
}

impl std::ops::Deref for Store {
    type Target = TriviumStorage;
    fn deref(&self) -> &Self::Target {
        &self.db
    }
}

fn new_store(dim: usize) -> Store {
    let dir = tempfile::tempdir().expect("[TEST] 建临时目录失败");
    let path = dir.path().join("test.tdb");
    let db = TriviumStorage::with_dim(
        path.to_str()
            .expect("[TEST] 路径非 UTF-8"),
        dim,
    )
    .expect("[TEST] 打开 TriviumDB 失败");
    Store { _dir: dir, db }
}

async fn seed(store: &Store, balls: Vec<Ball>, pipes: Vec<Pipe>) {
    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    for b in &balls {
        tx.upsert_ball(b).await.unwrap();
    }
    for p in &pipes {
        tx.upsert_pipe(p).await.unwrap();
    }
    tx.commit().await.unwrap();
}

fn ball(id: u64, size: f64, dim: usize) -> Ball {
    let mut b = dayu_testkit::sample_ball(id, size, vec![0.5; dim]);
    b.content_list = vec![Content {
        id: ContentId(7),
        text: format!("球{id}的内容"),
        encoding: ContentEncoding::Raw,
        source: TurnId(format!("session-{id}/turn-3")),
        injected_count: 2,
        status: ContentStatus::Active,
        created_at: Some(chrono::Utc::now()),
    }];
    b
}

#[tokio::test]
async fn allocated_ball_ids_are_monotonic_and_unique() {
    let store = new_store(8);
    let mut seen = std::collections::HashSet::new();
    let mut prev = 0u64;
    for _ in 0..50 {
        let id = store
            .allocate_ball_id()
            .await
            .unwrap();
        assert!(id.0 > prev, "ID 必须严格递增：{} 之后是 {}", prev, id.0);
        assert!(seen.insert(id.0), "ID 不得重复：{}", id.0);
        prev = id.0;
    }
}

#[tokio::test]
async fn upsert_then_get_roundtrips_every_field() {
    let store = new_store(8);
    let original = ball(1, 3.5, 8);
    seed(&store, vec![original.clone()], vec![]).await;

    let got = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .expect("球必须存在");

    assert_eq!(got.id, original.id);
    assert!((got.ball_stored_size - 3.5).abs() < 1e-9, "size 必须原样读回");
    assert_eq!(got.embedding, original.embedding, "向量必须原样读回");
    assert_eq!(got.content_list.len(), 1);
    let c = &got.content_list[0];
    assert_eq!(c.text, "球1的内容");
    assert_eq!(c.source, TurnId("session-1/turn-3".to_string()), "来源回合必须持久化");
    assert_eq!(c.injected_count, 2, "注入计数必须持久化");
    assert_eq!(c.status, ContentStatus::Active);
    assert_eq!(got.status, BallStatus::Active);
}

#[tokio::test]
async fn get_balls_matches_individual_gets() {
    let store = new_store(8);
    let balls: Vec<Ball> = (1..=5)
        .map(|i| ball(i, i as f64, 8))
        .collect();
    seed(&store, balls.clone(), vec![]).await;

    let ids: Vec<BallId> = balls
        .iter()
        .map(|b| b.id)
        .collect();
    let batch = store
        .get_balls(&ids)
        .await
        .unwrap();
    assert_eq!(batch.len(), 5);

    for b in &batch {
        let single = store
            .get_ball(b.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(single.ball_stored_size, b.ball_stored_size);
        assert_eq!(single.embedding, b.embedding);
    }

    // 不存在的 ID 必须被静默跳过，而不是报错或返回占位
    let missing = store
        .get_balls(&[BallId(999)])
        .await
        .unwrap();
    assert!(missing.is_empty(), "不存在的球应被跳过：{missing:?}");
}

#[tokio::test]
async fn load_subgraph_respects_depth() {
    let store = new_store(8);
    // 链：1 - 2 - 3 - 4，粗细 0.5
    let balls: Vec<Ball> = (1..=4)
        .map(|i| ball(i, 1.0, 8))
        .collect();
    let pipes = vec![
        dayu_testkit::sample_pipe(1, 1, 2, 0.5),
        dayu_testkit::sample_pipe(2, 2, 3, 0.5),
        dayu_testkit::sample_pipe(3, 3, 4, 0.5),
    ];
    seed(&store, balls, pipes).await;

    let depth1 = store
        .load_subgraph(&[BallId(1)], 1)
        .await
        .unwrap();
    let ids1: std::collections::HashSet<u64> = depth1
        .balls
        .iter()
        .map(|b| b.id.0)
        .collect();
    assert_eq!(ids1, [1, 2].into_iter().collect(), "depth=1 只到直接邻居");

    let depth2 = store
        .load_subgraph(&[BallId(1)], 2)
        .await
        .unwrap();
    let ids2: std::collections::HashSet<u64> = depth2
        .balls
        .iter()
        .map(|b| b.id.0)
        .collect();
    assert_eq!(ids2, [1, 2, 3].into_iter().collect(), "depth=2 到两跳");

    let depth9 = store
        .load_subgraph(&[BallId(1)], 9)
        .await
        .unwrap();
    assert_eq!(depth9.balls.len(), 4, "深度超过链路长度时返回整条链");

    // 子图里的管道两端必须都在子图内，否则上层会拿到悬空边
    for p in &depth2.pipes {
        assert!(ids2.contains(&p.a.0) && ids2.contains(&p.b.0), "子图管道端点必须在球集合内：{p:?}");
    }
}

#[tokio::test]
async fn increment_ball_size_materializes_decay() {
    let store = new_store(8);
    let mut original = ball(1, 5.0, 8);
    // 让球看起来是 30 天前浇的水：不物化的话 size 会从 5.0 继续累加
    original.last_watered = chrono::Utc::now() - chrono::Duration::days(30);
    original.ball_stability = 7.0;
    seed(&store, vec![original], vec![]).await;

    let now = chrono::Utc::now();
    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    // size_gamma = 0 → 不乘饱和因子，只验衰减物化
    tx.add_ball_water(
        BallId(1),
        1.0,
        true,
        now,
        &WaterParams {
            size_gamma: 0.0,
            s_decay_days: 0.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let after = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert!(
        after.ball_stored_size < 5.0,
        "衰减必须物化：30 天后 5.0 + 1.0 不应得到 ≥6.0，实际 {}",
        after.ball_stored_size
    );
    assert!(after.last_watered > now - chrono::Duration::seconds(5), "浇水时间必须刷新");
}

#[tokio::test]
async fn rollback_discards_all_writes() {
    let store = new_store(8);
    seed(&store, vec![ball(1, 1.0, 8)], vec![]).await;

    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.upsert_ball(&ball(2, 9.0, 8))
        .await
        .unwrap();
    tx.update_ball_status(BallId(1), BallStatus::Archived)
        .await
        .unwrap();
    tx.rollback().await.unwrap();

    assert!(
        store
            .get_ball(BallId(2))
            .await
            .unwrap()
            .is_none(),
        "回滚后新球不得存在"
    );
    assert_eq!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap()
            .status,
        BallStatus::Active,
        "回滚后状态必须复原"
    );
}

#[tokio::test]
async fn list_balls_filters_by_status() {
    let store = new_store(8);
    seed(
        &store,
        (1..=3)
            .map(|i| ball(i, 1.0, 8))
            .collect(),
        vec![],
    )
    .await;

    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.update_ball_status(BallId(2), BallStatus::Archived)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let active = store
        .list_balls(Some(BallStatus::Active))
        .await
        .unwrap();
    let archived = store
        .list_balls(Some(BallStatus::Archived))
        .await
        .unwrap();
    let all = store
        .list_balls(None)
        .await
        .unwrap();

    assert_eq!(active.len(), 2);
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].id, BallId(2));
    assert_eq!(all.len(), 3, "None 表示全部，含归档");
}

#[tokio::test]
async fn pipe_endpoints_are_normalized() {
    let store = new_store(8);
    seed(
        &store,
        vec![ball(1, 1.0, 8), ball(2, 1.0, 8)],
        // 故意反着传：a > b
        vec![dayu_testkit::sample_pipe(1, 2, 1, 0.5)],
    )
    .await;

    let pipes = store
        .list_pipes()
        .await
        .unwrap();
    assert_eq!(pipes.len(), 1);
    assert!(pipes[0].a < pipes[0].b, "管道端点必须规范化成 a<b，实际 a={:?} b={:?}", pipes[0].a, pipes[0].b);
}

#[tokio::test]
async fn search_by_embedding_returns_nearest_first() {
    let store = new_store(8);
    let dim = 8;
    let mut balls = Vec::new();
    for i in 0..4usize {
        let mut v = vec![0.0f32; dim];
        v[i] = 1.0;
        balls.push(dayu_testkit::sample_ball(i as u64, 1.0, v));
    }
    seed(&store, balls, vec![]).await;

    // 查询贴近轴 2
    let mut q = vec![0.0f32; dim];
    q[2] = 1.0;
    let hits = store
        .search_by_embedding(&q, 2)
        .await
        .unwrap();

    assert_eq!(hits.len(), 2, "top_k 必须被遵守");
    assert_eq!(hits[0].0, BallId(2), "最近的必须排第一");
    assert!(
        hits[0].1 > hits[1].1,
        "相似度必须降序：{:?}",
        hits.iter()
            .map(|(id, s)| (id.0, s))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn active_ball_count_ignores_archived() {
    let store = new_store(8);
    seed(
        &store,
        (1..=4)
            .map(|i| ball(i, 1.0, 8))
            .collect(),
        vec![],
    )
    .await;
    assert_eq!(
        store
            .active_ball_count()
            .await
            .unwrap(),
        4
    );

    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.update_ball_status(BallId(1), BallStatus::Archived)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        store
            .active_ball_count()
            .await
            .unwrap(),
        3
    );
}

// ============================================================
// 物理删除（docs/32 R6）
//
// 合并的最后一一步靠它。上层能依赖的承诺只有两条：球没了、它的边也没了。
// 如果这里留悬挂边，合并后图里就有指向不存在球的管道，流动会读到 None。
// ============================================================

#[tokio::test]
async fn delete_ball_removes_ball_and_its_edges() {
    let store = new_store(8);
    // 1—2—3 链，外加 4 孤立
    let pipes = vec![dayu_testkit::sample_pipe(1, 1, 2, 0.5), dayu_testkit::sample_pipe(2, 2, 3, 0.5)];
    seed(
        &store,
        (1..=4)
            .map(|i| ball(i, 1.0, 8))
            .collect(),
        pipes,
    )
    .await;

    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.delete_ball(BallId(2))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert!(
        store
            .get_ball(BallId(2))
            .await
            .unwrap()
            .is_none(),
        "球必须被物理删除"
    );
    assert!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .is_some(),
        "邻居不能被误删"
    );

    // 子图里不能再有指向 2 的边——否则流动会走到不存在的球
    let sub = store
        .load_subgraph(&[BallId(1), BallId(3)], 1)
        .await
        .unwrap();
    assert!(
        sub.pipes
            .iter()
            .all(|p| p.a != BallId(2) && p.b != BallId(2)),
        "删除后不该留下指向它的管道: {:?}",
        sub.pipes
            .iter()
            .map(|p| (p.a.0, p.b.0))
            .collect::<Vec<_>>()
    );
    assert_eq!(sub.pipes.len(), 0, "1—2—3 链在 2 被删后不该还剩边");
}

#[tokio::test]
async fn delete_ball_is_idempotent_and_rollback_safe() {
    let store = new_store(8);
    seed(&store, vec![ball(1, 1.0, 8)], vec![]).await;

    // 事务回滚 → 球必须还在
    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.delete_ball(BallId(1))
        .await
        .unwrap();
    drop(tx);
    assert!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .is_some(),
        "未提交的删除不该生效"
    );

    // 已提交后再删一次：不存在的球不该报错（幂等）
    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.delete_ball(BallId(1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .is_none()
    );

    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.delete_ball(BallId(1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .is_none(),
        "重复删除应幂等"
    );
}

/// 条目 78：图版本号只在写事务提交后递增，只读不动它
#[tokio::test]
async fn graph_version_advances_only_on_writes() {
    let store = new_store(2);
    seed(&store, vec![ball(0, 1.0, 2)], vec![]).await;
    let v0 = store
        .graph_version()
        .await
        .unwrap();
    assert!(v0 >= 1, "seed 之后版本号必须 ≥ 1，实际 {v0}");

    let _ = store
        .list_balls(None)
        .await
        .unwrap();
    let _ = store
        .list_pipes()
        .await
        .unwrap();
    let _ = store
        .get_ball(BallId(0))
        .await
        .unwrap();
    assert_eq!(
        store
            .graph_version()
            .await
            .unwrap(),
        v0,
        "只读操作不能改版本号"
    );

    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.upsert_ball(&ball(1, 1.0, 2))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        store
            .graph_version()
            .await
            .unwrap(),
        v0 + 1,
        "写事务必须递增"
    );
}

/// 条目 78：版本号跨重开保持，否则重启后第一次结算必然误判为「没变过」
#[tokio::test]
async fn graph_version_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.tdb");
    let p = path.to_str().unwrap();

    let v1 = {
        let s = TriviumStorage::with_dim(p, 2).unwrap();
        assert_eq!(s.graph_version().await.unwrap(), 0, "新库从 0 开始");
        let mut tx = s
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&ball(0, 1.0, 2))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        s.flush().unwrap();
        s.graph_version().await.unwrap()
    };
    assert_eq!(v1, 1);

    let s2 = TriviumStorage::with_dim(p, 2).unwrap();
    assert_eq!(
        s2.graph_version()
            .await
            .unwrap(),
        v1,
        "重开后必须恢复版本号"
    );
}

// ============================================================
// 冷层（docs/01 条目 85）
// ============================================================

/// 条目 85：转入冷层的内容可按球 ID 回源，且多次转入是追加
#[tokio::test]
async fn cold_contents_are_appended_and_reloadable() {
    use dayu_domain::types::{Content, ContentEncoding, ContentId, ContentStatus, TurnId};

    let store = new_store(8);
    let mk = |id: u64, text: &str| Content {
        id: ContentId(id),
        text: text.to_string(),
        encoding: ContentEncoding::Raw,
        source: TurnId(format!("t{id}")),
        injected_count: 0,
        status: ContentStatus::Evicted,
        created_at: Some(chrono::Utc::now()),
    };

    // 第一轮：转 2 条
    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.append_cold_contents(BallId(7), vec![mk(1, "第一条"), mk(2, "第二条")])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let cold = store
        .load_cold_contents(BallId(7))
        .await
        .unwrap();
    assert_eq!(cold.len(), 2);
    assert_eq!(cold[0].text, "第一条");

    // 第二轮：再转 1 条，必须是追加不是覆盖
    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.append_cold_contents(BallId(7), vec![mk(3, "第三条")])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let cold = store
        .load_cold_contents(BallId(7))
        .await
        .unwrap();
    assert_eq!(cold.len(), 3, "冷层追加不覆盖");
    assert_eq!(cold[2].text, "第三条");

    // 没转过的球返回空
    assert!(
        store
            .load_cold_contents(BallId(99))
            .await
            .unwrap()
            .is_empty()
    );
}

/// 条目 85：冷层内容不进 `list_balls`，不污染活跃球扫描
#[tokio::test]
async fn cold_nodes_do_not_pollute_ball_listing() {
    use dayu_domain::types::{Content, ContentEncoding, ContentId, ContentStatus, TurnId};

    let store = new_store(8);
    seed(&store, vec![ball(1, 1.0, 8)], vec![]).await;

    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.append_cold_contents(
        BallId(1),
        vec![Content {
            id: ContentId(1),
            text: "旧内容".into(),
            encoding: ContentEncoding::Raw,
            source: TurnId("t".into()),
            injected_count: 0,
            status: ContentStatus::Evicted,
            created_at: Some(chrono::Utc::now()),
        }],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        store
            .list_balls(None)
            .await
            .unwrap()
            .len(),
        1,
        "冷层节点不能被当成球"
    );
}

// ============================================================
// 并发结算：两次强化都必须落下（`docs/01` 条目 4.1）
// ============================================================

/// 两个事务都基于同一个旧值开始，先后提交后**两次强化都要在**
///
/// 旧实现（settle 阶段算死最终值、commit 直接覆盖）会丢一次：
/// 两个事务各读 `1.0`，各写 `1.09`，后者覆盖前者。
///
/// 新实现只记水量，commit 持锁后读最新值重算 `room`，所以第二次
/// 会基于 `1.09` 叠加，得到 `1.09 + 0.1 × room(1.09)`。
#[tokio::test]
async fn concurrent_reinforcements_both_survive() {
    let store = new_store(8);
    let mut b = ball(1, 1.0, 8);
    b.ball_size_ceiling = 10.0;
    b.ball_stability = 3650.0;
    b.last_watered = chrono::Utc::now();
    seed(&store, vec![b], vec![]).await;

    let now = chrono::Utc::now();
    let params = WaterParams {
        size_gamma: 1.0,
        s_decay_days: 0.0,
        ..Default::default()
    };

    // 两个事务「同时」开始：都还没有看到对方的写入
    let mut tx1 = store
        .begin_transaction()
        .await
        .unwrap();
    let mut tx2 = store
        .begin_transaction()
        .await
        .unwrap();
    tx1.add_ball_water(BallId(1), 0.1, true, now, &params)
        .await
        .unwrap();
    tx2.add_ball_water(BallId(1), 0.1, true, now, &params)
        .await
        .unwrap();

    tx1.commit().await.unwrap();
    let after_a = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    let expect_a = 1.0 + 0.1 * 0.9;
    assert!(
        (after_a.ball_stored_size - expect_a).abs() < 1e-9,
        "第一次强化：期望 {expect_a}，实际 {}",
        after_a.ball_stored_size
    );

    tx2.commit().await.unwrap();
    let after_b = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    let room_b = 1.0 - expect_a / 10.0;
    let expect_b = expect_a + 0.1 * room_b;
    assert!(
        (after_b.ball_stored_size - expect_b).abs() < 1e-9,
        "第二次强化必须基于最新值叠加：期望 {expect_b}，实际 {}",
        after_b.ball_stored_size
    );
    assert!(after_b.ball_stored_size > 1.17, "两次强化都要留下痕迹（不能退化成一次）：{}", after_b.ball_stored_size);
    assert_eq!(after_b.revision, 2, "两次提交各升一次版本");
}

/// 管道的并发强化同理：两次增量都要在，不能后者覆盖前者
#[tokio::test]
async fn concurrent_pipe_strengthen_both_survive() {
    let store = new_store(8);
    let a = ball(1, 1.0, 8);
    let b = ball(2, 1.0, 8);
    let mut pipe = dayu_testkit::sample_pipe(1, 1, 2, 0.5);
    pipe.pipe_stability = 3650.0;
    pipe.last_flowed = chrono::Utc::now();
    seed(&store, vec![a, b], vec![pipe]).await;

    let now = chrono::Utc::now();
    let mut tx1 = store
        .begin_transaction()
        .await
        .unwrap();
    let mut tx2 = store
        .begin_transaction()
        .await
        .unwrap();
    tx1.add_pipe_weight(PipeId(1), BallId(1), BallId(2), 0.05, now, 1.0)
        .await
        .unwrap();
    tx2.add_pipe_weight(PipeId(1), BallId(1), BallId(2), 0.05, now, 1.0)
        .await
        .unwrap();

    tx1.commit().await.unwrap();
    tx2.commit().await.unwrap();

    let sub = store
        .load_subgraph(&[BallId(1), BallId(2)], 1)
        .await
        .unwrap();
    let got = sub
        .pipes
        .iter()
        .find(|p| p.id == PipeId(1))
        .unwrap();
    assert!((got.pipe_base_thickness - 0.6).abs() < 1e-6, "两次增量都要在：期望 0.6，实际 {}", got.pipe_base_thickness);
}

/// 同一个球在**同一事务内**多次加水要累加，而不是后者覆盖前者
#[tokio::test]
async fn repeated_water_in_one_tx_accumulates() {
    let store = new_store(8);
    let mut b = ball(1, 1.0, 8);
    b.ball_size_ceiling = 10.0;
    b.ball_stability = 3650.0;
    b.last_watered = chrono::Utc::now();
    seed(&store, vec![b], vec![]).await;

    let now = chrono::Utc::now();
    let params = WaterParams {
        size_gamma: 1.0,
        s_decay_days: 0.0,
        ..Default::default()
    };
    let mut tx = store
        .begin_transaction()
        .await
        .unwrap();
    tx.add_ball_water(BallId(1), 0.1, true, now, &params)
        .await
        .unwrap();
    tx.add_ball_water(BallId(1), 0.1, true, now, &params)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let got = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    // 0.2 的水一次性乘 room(1.0)=0.9
    assert!(
        (got.ball_stored_size - 1.18).abs() < 1e-9,
        "同事务内水量应合并后算一次 room：期望 1.18，实际 {}",
        got.ball_stored_size
    );
}
