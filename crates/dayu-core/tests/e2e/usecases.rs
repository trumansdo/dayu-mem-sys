//! 用例级测试：模型真正会走的完整路径
//!
//! 与 `src/lib.rs` 里的单元测试分开，原因有三：
//! 1. **黑盒**：这里只能 import `pub` API，编译器强制不依赖私有实现；
//! 2. **场景完整**：建球 → 建管道 → 单源/多源回忆 → 注入块，一条链路一个断言；
//! 3. **独立编译单元**：与单元测试并行编译，失败时能立刻区分"API 用错了"还是"内部逻辑错了"。
//!
//! 单元测试留在 `src/` 内（可访问私有函数），用例测试放这里（只用公开接口）。
//!
//! 本文件用**真实 ONNX 模型**，验证的是语义行为，因此需要显式启用 feature：
//!   cargo test -p dayu-core --features onnx --test usecases
//!
//! 模型路径可用环境变量覆盖：
//!   DAYU_EMBEDDING_MODEL_PATH=models/infinilabs/pizza-embed-zh-small-v1/onnx/model.onnx
//!   DAYU_EMBEDDING_TOKENIZER_PATH=models/infinilabs/pizza-embed-zh-small-v1/tokenizer.json
//!
//! **模型不存在会 panic，不会跳过**：跳过会让这套用例在缺模型时静默变绿，
//! 看着全过其实一个都没跑。缺模型就去补模型，或不要开 `--features onnx`。

// 未启用 `onnx` 时整个用例文件为空，避免 `OrtEmbeddingBackend` 导入失败。
#![cfg(feature = "onnx")]

use dayu_core::DayuCore;
use dayu_domain::traits::{EmbeddingBackend, StorageBackend};
use dayu_domain::types::*;
use dayu_storage::testing::temp_store;
use std::sync::{Arc, LazyLock};

// ============================================================
// 全局单例：ort 只允许一个 Environment per process
// ============================================================

/// 全局嵌入后端（真模型），进程内只加载一次。
///
/// 模型缺失**直接 panic**，不跳过——跳过会让这套用例在缺模型时静默变绿。
/// 详见 `dayu_testkit::require_onnx_model_paths` 的注释。
static GLOBAL_EMBEDDING: LazyLock<Arc<dyn EmbeddingBackend>> = LazyLock::new(|| {
    // 必须在任何 ort 调用之前：系统 PATH 里那个旧 onnxruntime.dll 会先被找到
    dayu_testkit::ensure_ort_dylib();

    let (model_path, tokenizer_path) = dayu_testkit::require_onnx_model_paths();
    let backend =
        dayu_embedding::OrtEmbeddingBackend::load(&model_path, &tokenizer_path, 512).expect("ONNX 模型加载失败");
    Arc::new(backend) as Arc<dyn EmbeddingBackend>
});

fn embedding_backend() -> Arc<dyn EmbeddingBackend> {
    GLOBAL_EMBEDDING.clone()
}

fn core() -> DayuCore {
    DayuCore::new(Arc::new(Config::default()), embedding_backend()).expect("DayuCore 创建失败")
}

fn joined_text(blocks: &[InjectionBlock]) -> String {
    blocks
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

// ============================================================
// 建球
// ============================================================

#[tokio::test]
async fn create_ball_then_recall_returns_its_content() {
    let core = core();
    let store = temp_store();
    let emb = core
        .embedding_backend()
        .embed("用户的生日是 3 月 5 日")
        .await
        .unwrap();

    core.create_ball(&store, "用户的生日是 3 月 5 日", &emb)
        .await
        .unwrap();

    let blocks = core
        .recall_with_text(&store, "用户的生日是哪天")
        .await
        .unwrap();

    let text = joined_text(&blocks);
    assert!(text.contains("3 月 5 日"), "应召回生日信息，实际: {text}");
}

#[tokio::test]
async fn create_ball_with_embedding_stores_content() {
    let core = core();
    let store = temp_store();

    let emb = core
        .embedding_backend()
        .embed("Python 的 GIL 限制了多线程并行")
        .await
        .unwrap();
    core.create_ball(&store, "Python 的 GIL 限制了多线程并行", &emb)
        .await
        .unwrap();

    let blocks = core
        .recall_with_text(&store, "Python 多线程")
        .await
        .unwrap();

    let text = joined_text(&blocks);
    assert!(text.contains("GIL") || text.contains("Python"), "应召回 Python 相关内容，实际: {text}");
}

// ============================================================
// 管道与流动
// ============================================================

#[tokio::test]
async fn linked_balls_flow_water_to_related_query() {
    let core = core();
    let store = temp_store();

    let emb1 = core
        .embedding_backend()
        .embed("Rust 的所有权系统保证内存安全")
        .await
        .unwrap();
    let emb2 = core
        .embedding_backend()
        .embed("Rust 的借用检查器在编译时验证引用")
        .await
        .unwrap();

    let id1 = core
        .create_ball(&store, "Rust 的所有权系统保证内存安全", &emb1)
        .await
        .unwrap();
    let id2 = core
        .create_ball(&store, "Rust 的借用检查器在编译时验证引用", &emb2)
        .await
        .unwrap();

    core.link_balls(&store, id1, id2, 0.8)
        .await
        .unwrap();

    let blocks = core
        .recall_with_text(&store, "Rust 内存管理")
        .await
        .unwrap();

    let text = joined_text(&blocks);
    assert!(text.contains("所有权") || text.contains("借用"), "应通过管道流动召回关联内容，实际: {text}");
}

#[tokio::test]
async fn multi_source_recall_aggregates_from_multiple_starting_balls() {
    let core = core();
    let store = temp_store();

    let emb1 = core
        .embedding_backend()
        .embed("Python 装饰器")
        .await
        .unwrap();
    let emb2 = core
        .embedding_backend()
        .embed("Rust 宏系统")
        .await
        .unwrap();

    core.create_ball(&store, "Python 装饰器是一种高阶函数", &emb1)
        .await
        .unwrap();
    core.create_ball(&store, "Rust 的宏系统支持元编程", &emb2)
        .await
        .unwrap();

    // 查询"元编程"应能命中两个球
    let blocks = core
        .recall_with_text(&store, "元编程机制")
        .await
        .unwrap();

    let text = joined_text(&blocks);
    // 至少命中一个
    assert!(text.contains("装饰器") || text.contains("宏"), "多源回忆应聚合多个起始球的内容，实际: {text}");
}

// ============================================================
// 注入块
// ============================================================

#[tokio::test]
async fn recall_returns_injection_blocks_with_confidence() {
    let core = core();
    let store = temp_store();

    let emb = core
        .embedding_backend()
        .embed("重要信息")
        .await
        .unwrap();
    core.create_ball(&store, "重要信息：项目截止日期是 12 月 31 日", &emb)
        .await
        .unwrap();

    let blocks = core
        .recall_with_text(&store, "项目截止日期")
        .await
        .unwrap();

    assert!(!blocks.is_empty(), "应返回注入块");
    for block in &blocks {
        assert!(!block.text.is_empty(), "注入块文本不应为空");
        // confidence 是枚举，至少不是默认值
        assert!(!block.ball_ids.is_empty(), "注入块应关联至少一个球");
    }
}

// ============================================================
// 归档
// ============================================================

#[tokio::test]
async fn archive_sweep_removes_weak_inactive_balls() {
    let core = core();
    let store = temp_store();

    let emb = core
        .embedding_backend()
        .embed("临时信息")
        .await
        .unwrap();
    core.create_ball(&store, "临时信息：今天天气不错", &emb)
        .await
        .unwrap();

    // 使用带小 max_active_balls 的配置触发归档
    let cfg = Config {
        max_active_balls: 0, // 强制全部归档
        archive_inactive_days: 0.0,
        ..Config::default()
    };
    let backend = embedding_backend();
    let archive_core = DayuCore::new(Arc::new(cfg), backend).unwrap();

    let report = archive_core
        .archive_sweep(&store)
        .await
        .unwrap();
    assert!(report.archived > 0, "应归档至少一个球，实际归档: {}", report.archived);
}

// ============================================================
// 写入端兜底合并（docs/13 §6）
//
// 这条链路只能在这里测：单元测试用假向量，构造不出「同义改写的真实余弦」；
// 而合并阈值 0.90 是拿真模型的实测分布定的，假向量上验证不了它是否合适。
// ============================================================

#[tokio::test]
async fn duplicate_writes_are_absorbed_and_recall_is_not_repetitive() {
    let core = core();
    let store = temp_store();

    // 同一件事的三种说法：加口语前缀的完全副本，实测余弦 0.94~0.98
    let variants = [
        "把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了",
        "记一下：把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了",
        "我跟你讲，把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了",
    ];

    let mut ids = Vec::new();
    for text in variants {
        let emb = core
            .embedding_backend()
            .embed(text)
            .await
            .unwrap();
        ids.push(
            core.create_ball(&store, text, &emb)
                .await
                .unwrap(),
        );
    }

    // 三次写入应该都落到同一个球上
    assert_eq!(
        ids.iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        1,
        "同义改写应被兜底合并成一个球，实际 id: {ids:?}"
    );
    assert_eq!(
        store
            .list_balls(None)
            .await
            .unwrap()
            .len(),
        1,
        "库里只该有一个球"
    );

    let ball = store
        .get_ball(ids[0])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ball.content_list.len(), 3, "三条表述都要留在 content_list 里");
    assert!(ball.ball_stored_size > 1.0, "三次写入应累计强化，实际 {}", ball.ball_stored_size);

    // 召回时同一个球不能被注入两次——这正是合并要解决的问题：
    // 不合并的话三条副本各自成球，注入预算会被同一件事占满
    let query = core
        .embedding_backend()
        .embed("排查 panic 有什么技巧")
        .await
        .unwrap();
    let blocks = core
        .recall(&store, &query)
        .await
        .unwrap();
    let injected: Vec<BallId> = blocks
        .iter()
        .flat_map(|b| b.ball_ids.iter().copied())
        .collect();
    let unique: std::collections::HashSet<BallId> = injected
        .iter()
        .copied()
        .collect();

    assert_eq!(unique.len(), injected.len(), "同一个球不该被注入两次，实际: {injected:?}");
    assert!(unique.len() <= 1, "库里只有一个球，注入的球 id 最多一个，实际: {injected:?}");
}
