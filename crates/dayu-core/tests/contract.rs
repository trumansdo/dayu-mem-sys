//! dayu-core 对外契约（crate 级集成测试）
//!
//! `DayuCore` 是插件、CLI、评测服务唯一接触的门面。单元测试能访问私有方法，
//! 改实现时它跟着一起改，因此**证明不了对外承诺**。这里只用 `pub` API。
//!
//! 覆盖 `docs/32`（球合并机制）落在门面上的三条承诺：
//! 1. `merge_sweep` 返回的报告与库的真实状态自洽
//! 2. `dry_run` 只统计、不落库
//! 3. `create_ball` 命中兜底时返回**已有球的 id**，调用方不必关心是否新建

use std::sync::Arc;

use dayu_core::DayuCore;
use dayu_core::correction::CorrectionOp;
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::{Ball, BallId, BallStatus, Config, ContentEncoding, ContentId, ContentStatus, TurnId};
use dayu_storage::testing::{seed, temp_store};

fn core() -> DayuCore {
    DayuCore::new(Arc::new(Config::default()), Arc::new(dayu_embedding::TestEmbeddingBackend::new(8)))
        .expect("[TEST] 构造 DayuCore 失败")
}

/// 三个球：A—B 余弦 0.95、B—C 余弦 0.95、A—C 余弦 0.805（低于默认 0.88）
fn transitive() -> Vec<dayu_domain::types::Ball> {
    vec![ball(1, 5.0, [1.0, 0.0]), ball(2, 3.0, [0.95, 0.3122]), ball(3, 2.0, [0.805, 0.593])]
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
        created_at: Some(chrono::Utc::now()),
    }];
    b
}

#[tokio::test]
async fn merge_sweep_report_is_consistent_with_store() {
    let store = temp_store();
    seed(&store, transitive(), vec![]).await;
    let before = store
        .list_balls(Some(BallStatus::Active))
        .await
        .unwrap()
        .len();

    let report = core()
        .merge_sweep(&store)
        .await
        .unwrap();

    let after = store
        .list_balls(Some(BallStatus::Active))
        .await
        .unwrap()
        .len();
    assert_eq!(report.scanned, before, "scanned 必须是扫描到的 Active 球数");
    assert_eq!(report.balls_removed, before - after, "报告里的删除数必须等于库里真实减少的球数");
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
    let core = DayuCore::new(Arc::new(config), Arc::new(dayu_embedding::TestEmbeddingBackend::new(8))).unwrap();

    let report = core
        .merge_sweep(&store)
        .await
        .unwrap();

    assert!(report.dry_run);
    assert_eq!(report.clusters, 1, "试运行仍要统计出簇");
    assert_eq!(report.merged, 0, "试运行不能真的合并");
    assert_eq!(
        store
            .list_balls(None)
            .await
            .unwrap()
            .len(),
        3,
        "试运行后库里必须一个球都没少"
    );
}

#[tokio::test]
async fn create_ball_returns_existing_id_when_absorbed() {
    let store = temp_store();
    seed(&store, vec![ball(1, 8.0, [0.6, 0.6])], vec![]).await;

    let got = core()
        .create_ball(&store, "同一个意思换个说法", &[0.6; 2])
        .await
        .unwrap();

    assert_eq!(got, BallId(1), "命中兜底时必须返回已有球的 id");
    assert_eq!(
        store
            .list_balls(None)
            .await
            .unwrap()
            .len(),
        1,
        "不该新建球"
    );

    let ball = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ball.content_list.len(), 2, "新内容要并进 content_list");
}

// ============================================================
// 纠正机制契约（docs/02 七）
// ============================================================

/// 条目 87 + 89 + 90：否定 = 扣强度 + 标记 contested + 写审计
#[tokio::test]
async fn negate_reduces_size_marks_contested_and_audits() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 8.0, [0.6, 0.6])], vec![]).await;

    let out = core
        .correct(
            &store,
            CorrectionOp::Negate {
                ball_id: BallId(1),
                severity: 1.0,
                reason: "用户说记错了".into(),
            },
        )
        .await
        .unwrap();

    assert!(out.applied);
    assert_eq!(out.size_before, 8.0);
    assert_eq!(out.size_after, 4.0, "severity 1.0 × negate_ratio 0.5 → 砍一半");
    assert_eq!(out.status_after, BallStatus::Contested, "单次否定只标争议，不删除");

    let logs = core
        .correction_logs(&store)
        .await
        .unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].id, out.log_id);
    assert!(logs[0].reversible, "软操作必须可逆");
    // 条目 92：原值快照是恢复的唯一依据
    let old: Ball = serde_json::from_value(logs[0].old_value.clone()).unwrap();
    assert_eq!(old.ball_stored_size, 8.0);
    assert_eq!(old.status, BallStatus::Active);
}

/// 条目 90：确认与否定对称——加强度、恢复 active
#[tokio::test]
async fn confirm_is_the_mirror_of_negate() {
    let store = temp_store();
    let core = core();
    let mut b = ball(1, 4.0, [0.6, 0.6]);
    b.status = BallStatus::Contested;
    seed(&store, vec![b], vec![]).await;

    let out = core
        .correct(
            &store,
            CorrectionOp::Confirm {
                ball_id: BallId(1),
                reason: "用户确认".into(),
            },
        )
        .await
        .unwrap();

    assert!(out.size_after > 4.0, "确认应加强度");
    assert_eq!(out.status_after, BallStatus::Active, "确认后争议解除");
}

/// 条目 88：默认软删——球还在，只是归档
#[tokio::test]
async fn forget_is_soft_by_default() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 5.0, [0.6, 0.6])], vec![]).await;

    core.correct(
        &store,
        CorrectionOp::Forget {
            ball_id: BallId(1),
            hard: false,
            reason: "先收起来".into(),
        },
    )
    .await
    .unwrap();

    let b = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .expect("软删后球仍在");
    assert_eq!(b.status, BallStatus::Archived);
    assert_eq!(b.ball_stored_size, 5.0, "软删不动强度");
}

/// 条目 88 + 92：硬删不可逆，回滚被拒绝，但日志保留
#[tokio::test]
async fn hard_forget_is_irreversible_but_audited() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 5.0, [0.6, 0.6])], vec![]).await;

    let out = core
        .correct(
            &store,
            CorrectionOp::Forget {
                ball_id: BallId(1),
                hard: true,
                reason: "永远忘掉".into(),
            },
        )
        .await
        .unwrap();

    assert!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .is_none(),
        "硬删后球没了"
    );
    assert!(
        !store
            .list_correction_logs()
            .await
            .unwrap()[0]
            .reversible
    );
    assert!(
        core.undo(&store, out.log_id)
            .await
            .is_err(),
        "硬删不可回滚"
    );
    assert_eq!(
        core.correction_logs(&store)
            .await
            .unwrap()
            .len(),
        1,
        "日志必须保留——它是「这个球曾经存在过」的唯一记录"
    );
}

/// 条目 92：软删可逆，回滚恢复原状态
#[tokio::test]
async fn undo_restores_soft_deleted_state() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 6.0, [0.6, 0.6])], vec![]).await;

    let out = core
        .correct(
            &store,
            CorrectionOp::Negate {
                ball_id: BallId(1),
                severity: 1.0,
                reason: "否定".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap()
            .status,
        BallStatus::Contested
    );

    core.undo(&store, out.log_id)
        .await
        .unwrap();

    let restored = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.ball_stored_size, 6.0, "强度按日志回补");
    assert_eq!(restored.status, BallStatus::Active, "状态回滚");
    assert_eq!(
        core.correction_logs(&store)
            .await
            .unwrap()
            .len(),
        2,
        "回滚本身也写日志（回退的回退）"
    );
}

/// 条目 89：移除一条内容按条数占比扣减，内容软删不物理删
#[tokio::test]
async fn remove_content_deducts_proportionally() {
    let store = temp_store();
    let core = core();
    let mut b = ball(1, 6.0, [0.6, 0.6]);
    b.content_list
        .push(dayu_domain::types::Content {
            id: ContentId(8),
            text: "第二条".into(),
            encoding: ContentEncoding::Raw,
            source: TurnId("turn-2".into()),
            injected_count: 0,
            status: ContentStatus::Active,
            created_at: Some(chrono::Utc::now()),
        });
    seed(&store, vec![b], vec![]).await;

    let out = core
        .correct(
            &store,
            CorrectionOp::RemoveContent {
                ball_id: BallId(1),
                content_id: ContentId(8),
                reason: "这条不对".into(),
            },
        )
        .await
        .unwrap();

    // 两条内容各占一半
    assert!((out.size_after - 3.0).abs() < 1e-9, "实际 {}", out.size_after);
    let after = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.content_list.len(), 2, "内容软删，不物理移除");
    let removed = after
        .content_list
        .iter()
        .find(|c| c.id == ContentId(8))
        .unwrap();
    assert_eq!(removed.status, ContentStatus::Archived);
}

/// 条目 87：目标不存在时日志仍写入（记录「曾经想纠正什么」）
#[tokio::test]
async fn correcting_missing_target_still_audits() {
    let store = temp_store();
    let core = core();

    let out = core
        .correct(
            &store,
            CorrectionOp::Forget {
                ball_id: BallId(99),
                hard: false,
                reason: "不存在的球".into(),
            },
        )
        .await
        .unwrap();

    assert!(!out.applied, "目标不存在时不做状态变更");
    let logs = core
        .correction_logs(&store)
        .await
        .unwrap();
    assert_eq!(logs.len(), 1, "但意图必须留痕");
    assert!(logs[0].old_value.is_null());
}

/// 条目 91：语义矛盾只标记 contested，不扣强度、不删除
#[tokio::test]
async fn implicit_contradiction_marks_contested_only() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 7.0, [0.6, 0.6])], vec![]).await;

    // 注入球嵌入 [0.6, 0.6]，用户后续输入与之正交 → 余弦 0 < 阈值 0.3
    let marked = core
        .detect_implicit_correction(&store, &[(BallId(1), vec![0.6, 0.6])], &[0.6, -0.6], "其实我喜欢简洁一点")
        .await
        .unwrap();

    assert_eq!(marked, vec![BallId(1)]);
    let after = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.status, BallStatus::Contested);
    assert_eq!(after.ball_stored_size, 7.0, "隐式纠正不扣强度");
    assert_eq!(after.ball_stability, 7.0, "隐式纠正不重置 S");

    let logs = core
        .correction_logs(&store)
        .await
        .unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].source, "user_implicit");
    assert!(logs[0].reversible);
}

/// 条目 91：语义一致时不标记
#[tokio::test]
async fn consistent_input_marks_nothing() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 7.0, [0.6, 0.6])], vec![]).await;

    let marked = core
        .detect_implicit_correction(&store, &[(BallId(1), vec![0.6, 0.6])], &[0.6, 0.6], "对")
        .await
        .unwrap();

    assert!(marked.is_empty());
    assert_eq!(
        store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap()
            .status,
        BallStatus::Active
    );
}

/// 条目 22：已 contested 的球不重复标记，且仍参与检索
#[tokio::test]
async fn contested_ball_is_not_remarked_but_still_searchable() {
    let store = temp_store();
    let core = core();
    let mut b = ball(1, 7.0, [0.6, 0.6]);
    b.status = BallStatus::Contested;
    seed(&store, vec![b], vec![]).await;

    let marked = core
        .detect_implicit_correction(&store, &[(BallId(1), vec![0.6, 0.6])], &[0.6, -0.6], "矛盾")
        .await
        .unwrap();
    assert!(marked.is_empty(), "已经争议的不重复标记");
    assert_eq!(
        core.correction_logs(&store)
            .await
            .unwrap()
            .len(),
        0,
        "不该写多余日志"
    );

    let hits = store
        .search_by_embedding(&[0.6, 0.6], 5)
        .await
        .unwrap();
    assert!(
        hits.iter()
            .any(|(id, _)| *id == BallId(1)),
        "contested 球必须仍可被检索到——它只是有争议，不是不存在"
    );
}

/// 条目 22/34：归档球仍可被强线索直接命中（唤醒路径），
/// 但作为**中间节点**不参与扩散——否则「休眠」形同虚设
#[tokio::test]
async fn archived_ball_is_not_lit_as_intermediate() {
    let store = temp_store();
    let core = core();
    let mut archived = ball(2, 7.0, [0.6, 0.6]);
    archived.status = BallStatus::Archived;
    seed(
        &store,
        vec![ball(1, 7.0, [0.6, 0.6]), archived],
        vec![dayu_domain::types::Pipe {
            id: dayu_domain::types::PipeId(0),
            a: BallId(1),
            b: BallId(2),
            pipe_base_thickness: 1.0,
            pipe_stability: 7.0,
            last_blocked_at: None,
            blocked_pass_count_stored: 0,
            last_flowed: chrono::Utc::now(),
            source: dayu_domain::types::PipeSource::Manual,
            status: dayu_domain::types::PipeStatus::Active,
            revision: 0,
        }],
    )
    .await;

    let blocks = core
        .recall(&store, &[0.6, 0.6])
        .await
        .unwrap();
    let injected: Vec<BallId> = blocks
        .iter()
        .flat_map(|b| b.ball_ids.clone())
        .collect();
    assert!(!injected.contains(&BallId(2)), "归档球作为中间节点不该被点亮、更不该被注入");
}

// ============================================================
// 球分裂（docs/01 条目 63）
// ============================================================

fn content(id: u64, text: &str) -> dayu_domain::types::Content {
    dayu_domain::types::Content {
        id: ContentId(id),
        text: text.to_string(),
        encoding: ContentEncoding::Raw,
        source: TurnId(format!("turn-{id}")),
        injected_count: 0,
        status: ContentStatus::Active,
        created_at: Some(chrono::Utc::now()),
    }
}

/// 条目 63：两条相近 + 一条正交 → 拆成两个球，强度按内容数守恒分配
#[tokio::test]
async fn split_separates_incoherent_cluster() {
    let store = temp_store();

    let mut b = ball(1, 9.0, [0.6, 0.6]);
    b.content_list = vec![content(0, "养猫"), content(1, "养猫的注意事项"), content(2, "股票估值")];
    seed(&store, vec![b], vec![]).await;

    let mut fixed = dayu_core::split::FixedEmbeddings::default();
    fixed
        .0
        .insert("养猫".into(), vec![1.0, 0.0]);
    fixed
        .0
        .insert("养猫的注意事项".into(), vec![0.98, 0.2]);
    fixed
        .0
        .insert("股票估值".into(), vec![0.0, 1.0]);

    // 默认 min_contents = 5，这个用例只有 3 条内容——降低到 3 才能测到判据本身
    let mut cfg = Config::default();
    cfg.split.min_contents = 3;
    let core = DayuCore::new(Arc::new(cfg), Arc::new(dayu_embedding::TestEmbeddingBackend::new(8))).unwrap();

    let out = dayu_core::split::split_ball(core.config(), &store, &fixed, BallId(1), core.now())
        .await
        .unwrap()
        .expect("内聚度不足，应当分裂");

    assert_eq!(out.clusters, 2);
    assert_eq!(out.created.len(), 1);

    let kept = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    let new = store
        .get_ball(out.created[0])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.content_list.len(), 2, "最大簇留在原球");
    assert_eq!(new.content_list.len(), 1);

    // 条目 89 的对称性：强度按内容数占比分，总量守恒
    assert!((kept.ball_stored_size + new.ball_stored_size - 9.0).abs() < 1e-9);
    assert!((kept.ball_stored_size - 6.0).abs() < 1e-9);
    assert!((new.ball_stored_size - 3.0).abs() < 1e-9);

    let logs = core
        .correction_logs(&store)
        .await
        .unwrap();
    assert_eq!(logs.len(), 1, "分裂必须留审计");
    assert_eq!(logs[0].correction_type, dayu_domain::types::CorrectionType::SplitBall);
}

/// 条目 63：内容本来就内聚 → 不分裂
#[tokio::test]
async fn coherent_ball_is_not_split() {
    let store = temp_store();

    let mut b = ball(1, 9.0, [0.6, 0.6]);
    b.content_list = vec![content(0, "养猫"), content(1, "养猫的注意事项")];
    seed(&store, vec![b], vec![]).await;

    let mut fixed = dayu_core::split::FixedEmbeddings::default();
    fixed
        .0
        .insert("养猫".into(), vec![1.0, 0.0]);
    fixed
        .0
        .insert("养猫的注意事项".into(), vec![0.98, 0.2]);

    // 条数降到 2，确保不是因为「条数不够」而跳过，而是真的因为内聚度高
    let mut cfg = Config::default();
    cfg.split.min_contents = 2;
    let core = DayuCore::new(Arc::new(cfg), Arc::new(dayu_embedding::TestEmbeddingBackend::new(8))).unwrap();

    let out = dayu_core::split::split_ball(core.config(), &store, &fixed, BallId(1), core.now())
        .await
        .unwrap();
    assert!(out.is_none(), "内聚度足够，不该分裂");
    assert_eq!(
        store
            .list_balls(None)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// 条目 63：内容条数不够 `min_contents` → 连判断都不做
///
/// 两条内容的内聚度只有一对余弦，噪声就能让它低于阈值。
#[tokio::test]
async fn too_few_contents_is_not_even_evaluated() {
    let store = temp_store();
    let mut b = ball(1, 9.0, [0.6, 0.6]);
    b.content_list = vec![content(0, "养猫"), content(1, "股票估值")];
    seed(&store, vec![b], vec![]).await;

    let mut fixed = dayu_core::split::FixedEmbeddings::default();
    fixed
        .0
        .insert("养猫".into(), vec![1.0, 0.0]);
    fixed
        .0
        .insert("股票估值".into(), vec![0.0, 1.0]);

    // 两条内容余弦 0，内聚度 0，但 min_contents = 5 让它们不该被拆
    let core = core();
    let out = dayu_core::split::split_ball(core.config(), &store, &fixed, BallId(1), core.now())
        .await
        .unwrap();
    assert!(out.is_none(), "内容太少不该分裂，哪怕内聚度为 0");
    assert_eq!(
        store
            .list_balls(None)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// 条目 43：管道归档需要「久未走通」与「已细到几乎不存在」两个条件同时满足
#[tokio::test]
async fn archive_sweep_retires_only_stale_thin_pipes() {
    let store = temp_store();
    let core = core();

    let old = chrono::Utc::now() - chrono::Duration::days(400);
    let fresh = chrono::Utc::now();
    let mk = |id: u64, w: f64, last: chrono::DateTime<chrono::Utc>| dayu_domain::types::Pipe {
        id: dayu_domain::types::PipeId(id),
        a: BallId(0),
        b: BallId(id + 1),
        pipe_base_thickness: w,
        // S=365：400 天后仍保留 33% 粗细，才测得出「久未走通但很粗要保留」
        pipe_stability: 365.0,
        last_blocked_at: None,
        blocked_pass_count_stored: 0,
        last_flowed: last,
        source: dayu_domain::types::PipeSource::Manual,
        status: dayu_domain::types::PipeStatus::Active,
        revision: 0,
    };

    seed(
        &store,
        vec![ball(0, 5.0, [0.6, 0.6]), ball(1, 5.0, [0.6, 0.6]), ball(2, 5.0, [0.6, 0.6]), ball(3, 5.0, [0.6, 0.6])],
        vec![
            mk(0, 0.005, old),   // 久未走通 + 极细 → 归档
            mk(1, 0.9, old),     // 久未走通但很粗 → 保留（强关联）
            mk(2, 0.005, fresh), // 极细但刚走过 → 保留
        ],
    )
    .await;

    let report = core
        .archive_sweep(&store)
        .await
        .unwrap();
    assert_eq!(report.archived_pipes, 1);

    let pipes = store
        .list_pipes()
        .await
        .unwrap();
    let retired: Vec<_> = pipes
        .iter()
        .filter(|p| p.status == dayu_domain::types::PipeStatus::Archived)
        .collect();
    assert_eq!(retired.len(), 1);
    assert_eq!(retired[0].id, dayu_domain::types::PipeId(0));
}

// ============================================================
// 结算可见性 / 可复现性 / 并发 / 崩溃恢复
// ============================================================

/// 条目 63：`recall` 返回后立刻可读强化——结算不能是"稍后生效"
#[tokio::test]
async fn settlement_is_visible_immediately_after_recall() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 5.0, [0.6, 0.6])], vec![]).await;

    let _ = core
        .recall(&store, &[0.6, 0.6])
        .await
        .unwrap();

    let after = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert!(after.ball_stored_size > 5.0, "recall 返回时强化必须已落库，实际 {}", after.ball_stored_size);
    assert!(after.last_watered > chrono::DateTime::<chrono::Utc>::MIN_UTC);
}

/// 条目 101：相同输入 → 注入块顺序与文本完全一致（前缀缓存的前提）
#[tokio::test]
async fn identical_input_produces_identical_injection() {
    let store = temp_store();
    let core = core();
    seed(&store, vec![ball(1, 5.0, [0.6, 0.6]), ball(2, 5.0, [0.6, 0.6]), ball(3, 5.0, [0.6, 0.6])], vec![]).await;

    let first = core
        .recall(&store, &[0.6, 0.6])
        .await
        .unwrap();
    let second = core
        .recall(&store, &[0.6, 0.6])
        .await
        .unwrap();

    let keys = |blocks: &[dayu_domain::types::InjectionBlock]| {
        blocks
            .iter()
            .map(|b| (b.ball_ids.clone(), b.rendered.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&first), keys(&second), "同一输入两次召回的注入顺序与文本必须完全一致");
}

/// 条目 81：多 task 并发读 + 单写，不丢更新、不 panic
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_reads_and_writes_do_not_lose_updates() {
    let store = Arc::new(temp_store());
    let core = Arc::new(core());
    seed(
        &store,
        (0..8)
            .map(|i| ball(i, 1.0, [0.6, 0.6]))
            .collect(),
        vec![],
    )
    .await;

    let mut tasks = Vec::new();
    // 4 个读
    for _ in 0..4 {
        let s = Arc::clone(&store);
        let c = Arc::clone(&core);
        tasks.push(tokio::spawn(async move {
            for _ in 0..10 {
                let _ = c
                    .recall(&*s, &[0.6, 0.6])
                    .await;
            }
        }));
    }
    // 2 个写
    for i in 0..2u64 {
        let s = Arc::clone(&store);
        let c = Arc::clone(&core);
        tasks.push(tokio::spawn(async move {
            for k in 0..10 {
                let _ = c
                    .create_ball(&*s, &format!("并发写入 {i}-{k}"), &[0.6, 0.6])
                    .await;
            }
        }));
    }
    for t in tasks {
        t.await
            .expect("并发任务不该 panic");
    }

    // 8 个原始球 + 20 次写入（可能被兜底吸收，但绝不该丢球）
    let count = store
        .list_balls(None)
        .await
        .unwrap()
        .len();
    assert!(count >= 8, "原始球不能丢，实际 {count}");
}

/// 条目 83：进程被 kill -9 后重开，已提交事务必须还在
///
/// 同进程内做不到「不 drop 就重开」——TriviumDB 的文件锁在 fd 上，
/// 不释放就是 `Database is already opened`。所以用子进程：写库后直接
/// `abort()`（等价 kill -9，锁由 OS 回收），父进程再打开验证 WAL 重放。
#[tokio::test]
async fn reopening_after_crash_replays_wal() {
    // 子进程分支：写一条球然后 abort
    if std::env::var("DAYU_CRASH_CHILD").is_ok() {
        let path = std::env::var("DAYU_CRASH_DB").expect("子进程需要 DAYU_CRASH_DB");
        let store = dayu_storage::TriviumStorage::with_dim(&path, 2).unwrap();
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&ball(1, 5.0, [0.6, 0.6]))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        // 不给 Drop 机会
        std::process::abort();
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crash.tdb");
    let path_str = path
        .to_str()
        .unwrap()
        .to_string();

    let exe = std::env::current_exe().expect("取测试二进制路径");
    let status = std::process::Command::new(exe)
        .args(["--exact", "reopening_after_crash_replays_wal", "--nocapture"])
        .env("DAYU_CRASH_CHILD", "1")
        .env("DAYU_CRASH_DB", &path_str)
        .status()
        .expect("启动子进程");
    assert!(!status.success(), "子进程应被 abort 终止");

    let reopened = dayu_storage::TriviumStorage::with_dim(&path_str, 2).unwrap();
    let ball = reopened
        .get_ball(BallId(1))
        .await
        .unwrap();
    assert!(ball.is_some(), "已提交事务必须在 WAL 重放后存活");
    assert_eq!(ball.unwrap().ball_stored_size, 5.0);
}

// ============================================================
// 隐式纠正（docs/01 条目 91）
// ============================================================

/// 条目 91：recall 记下注入快照，archive_turn 用它检测矛盾
///
/// 这是「宿主不需要自己维护注入状态」的证明：整个过程只调
/// `recall_with_qid` 和 `archive_turn`，中间的快照由内核写、内核读。
#[tokio::test]
async fn archive_turn_detects_contradiction_against_last_recall() {
    let store = temp_store();
    // 球 A 的语义方向是 [1, 0]
    let mut a = ball(1, 5.0, [1.0, 0.0]);
    a.content_list = vec![content(1, "用户喜欢猫")];
    seed(&store, vec![a], vec![]).await;

    let core = core();

    // 1. 注入：query 与 A 同向 → A 被注入 → 内核记快照
    let out = core
        .recall_with_qid(&store, &[1.0, 0.0], dayu_domain::types::QueryId("q-1".into()), Some("猫"))
        .await
        .unwrap();
    assert!(!out.injection_blocks.is_empty(), "应有注入块");
    let snap = store
        .latest_injection_snapshot()
        .await
        .unwrap();
    assert!(snap.is_some(), "recall 必须留下注入快照");
    assert_eq!(snap.unwrap().qid, "q-1");

    // 2. 下一轮：用户输入与 A 正交（cos=0 < 阈值 0.3）→ 判为矛盾
    // 注入时 A 被强化过，所以记的是「标记前后的相对变化」
    let size_before = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap()
        .ball_stored_size;
    let outcome = core
        .archive_turn(&store, "我其实很讨厌猫", &[0.0, 1.0])
        .await
        .unwrap();
    assert_eq!(outcome.contested, vec![BallId(1)], "应标记 contested");

    let a_after = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a_after.status, BallStatus::Contested, "只标争议，不删");
    assert!(
        (a_after.ball_stored_size - size_before).abs() < 1e-9,
        "标记 contested 不扣强度：{size_before} → {}",
        a_after.ball_stored_size
    );
}

/// 条目 91：没有注入快照时不做检测
#[tokio::test]
async fn archive_turn_without_snapshot_marks_nothing() {
    let store = temp_store();
    seed(&store, vec![ball(1, 5.0, [1.0, 0.0])], vec![]).await;

    let outcome = core()
        .archive_turn(&store, "随便说点什么", &[0.0, 1.0])
        .await
        .unwrap();

    assert!(outcome.contested.is_empty(), "没注入过就没有可比对的对象");
}

/// 条目 91：语义一致时不标记
#[tokio::test]
async fn archive_turn_keeps_status_when_semantically_consistent() {
    let store = temp_store();
    let mut a = ball(1, 5.0, [1.0, 0.0]);
    a.content_list = vec![content(1, "用户喜欢猫")];
    seed(&store, vec![a], vec![]).await;

    let core = core();
    core.recall_with_qid(&store, &[1.0, 0.0], dayu_domain::types::QueryId("q-2".into()), Some("猫"))
        .await
        .unwrap();

    // 用户继续聊猫（cos ≈ 1）→ 不该标矛盾
    let outcome = core
        .archive_turn(&store, "我家猫今天又拆家了", &[0.98, 0.2])
        .await
        .unwrap();
    assert!(outcome.contested.is_empty(), "语义一致不该标争议");

    let a_after = store
        .get_ball(BallId(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a_after.status, BallStatus::Active);
}
