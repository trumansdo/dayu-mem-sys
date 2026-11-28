//! Jev-Style 决策模型的真实模型集成测试（五层测试的**层 4**）
//!
//! 需要 `judge-decision` feature + 本机存在 GGUF 模型文件。
//! 默认全部 `#[ignore]`——首次加载模型要数秒，不适合每次 `cargo test`。
//!
//! # 跑法
//!
//! ```bash
//! # 用默认路径（本机 Jev-Style 下载位置）
//! ./build.sh test-judge -- --ignored
//!
//! # 或者指定模型
//! DAYU_DECISION_MODEL=/path/to/model.gguf ./build.sh test-judge -- --ignored
//! ```
//!
//! # 为什么这些断言值得写
//!
//! 层 1–3 用的是手工构造的假分数，只能验证「拿到分数之后」的逻辑。
//! 真正容易错的是**拿到分数之前**：分词是否和 Python 参考实现一致、
//! slot 位置是否指向 ` ->` 的最后一个 token、yes/no 两个 token id 是否
//! 真的对应模型词表里的那两个。这些只能靠真模型验证。
#![cfg(feature = "decision-model")]

use std::path::PathBuf;
use std::sync::OnceLock;

use dayu_domain::types::{BallId, DecisionModelConfig, JudgeInput};
use dayu_domain::traits::JudgeBackend;
use dayu_judge::DecisionModelBackend;

/// 本机 Jev-Style 下载位置
const DEFAULT_MODEL: &str =
    r"E:\dev_data\huggingface_models\chaoliangUNSW\Jev-Style-0.8B-Decision-v3-GGUF\Jev-Style-0.8B-Decision-v3-Q4_K_M.gguf";

/// 解析模型路径：环境变量优先，否则默认路径
///
/// 模型不存在时返回 `None`，测试自己 `return`——而不是 panic。
/// 理由是「这台机器没下模型」不是代码错误，测试应该跳过而不是失败。
fn model_path() -> Option<PathBuf> {
    let p = std::env::var("DAYU_DECISION_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(DEFAULT_MODEL));
    p.is_file().then_some(p)
}

fn config_for(path: PathBuf) -> DecisionModelConfig {
    DecisionModelConfig {
        enabled: true,
        model_path: path,
        // 测试用小上下文：输入只有几百 token
        n_ctx: 2048,
        // 单线程：CI 上多线程反而因为线程调度抖动
        n_threads: 1,
        ..DecisionModelConfig::default()
    }
}

fn backend() -> Option<&'static DecisionModelBackend> {
    static SHARED: OnceLock<Option<DecisionModelBackend>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let path = model_path()?;
            let cfg = config_for(path);
            Some(
                DecisionModelBackend::from_config(&cfg)
                    .expect("模型存在但加载失败——检查 GGUF 是否完整、llama.cpp 是否编译成功"),
            )
        })
        .as_ref()
}

/// 构造一个「候选明确属于选项 0」的输入
fn input_matching_option_zero() -> JudgeInput {
    JudgeInput {
        candidate_text: "支付网关连接池耗尽，上游超时三秒以上就复现。".into(),
        candidate_embedding: vec![1.0, 0.0, 0.0],
        recent_window: vec!["我们在排查一个线上故障。".into()],
        candidate_archetypes: vec![(BallId(1), 0.95), (BallId(2), 0.10)],
        candidate_summaries: vec![
            (BallId(1), "支付网关连接池在超时场景下耗尽".into()),
            (BallId(2), "前端按钮颜色调整".into()),
        ],
    }
}

/// 构造一个「候选和两个选项都不相干」的输入
fn input_matching_nothing() -> JudgeInput {
    JudgeInput {
        candidate_text: "今天中午吃了番茄炒蛋和米饭。".into(),
        candidate_embedding: vec![0.0, 1.0, 0.0],
        recent_window: vec!["我们在排查一个线上故障。".into()],
        candidate_archetypes: vec![(BallId(1), 0.05), (BallId(2), 0.02)],
        candidate_summaries: vec![
            (BallId(1), "支付网关连接池在超时场景下耗尽".into()),
            (BallId(2), "前端按钮颜色调整".into()),
        ],
    }
}

/// 层 4-1：模型能加载，且三个 slot token 与 `readout_config.json` 一致
///
/// 这是最先该跑的——如果 token id 对不上，后面所有分数都是错的。
#[tokio::test]
#[ignore = "需要 judge-decision feature + 本机 GGUF 模型"]
async fn gguf_backend_loads_and_validates_slot_tokens() {
    let Some(b) = backend() else {
        eprintln!("跳过：未找到 GGUF 模型（设 DAYU_DECISION_MODEL 或放到默认路径）");
        return;
    };
    // 加载成功本身就是断言：`from_config` 内部已按 `verify_slot_tokens`
    // 校验过 " yes"/" no"/" ->" 各自编码为单 token 且 id 匹配
    assert_eq!(b.capabilities().reason, true, "决策模型必须能给出 reason");
}

/// 层 4-2：候选明确匹配选项 0 时，argmax 应该是选项 0
///
/// 这是端到端正确性的最低门槛——如果模型连这么明显的匹配都判错，
/// 说明渲染格式或 slot 位置错了。
#[tokio::test]
#[ignore = "需要 judge-decision feature + 本机 GGUF 模型"]
async fn gguf_backend_picks_obvious_match() {
    let Some(b) = backend() else {
        eprintln!("跳过：未找到 GGUF 模型");
        return;
    };
    let verdict = b.judge(&input_matching_option_zero()).await.expect("推理失败");

    assert!(verdict.should_judge, "决策模型对 choice 任务恒返回 should_judge=true");
    assert_eq!(
        verdict.belongs_to,
        Some(BallId(1)),
        "候选明显匹配选项 0，实际选了 {:?}（reason: {}）",
        verdict.belongs_to,
        verdict.reason
    );
    assert!(
        verdict.belong_confidence > 0.5,
        "明显匹配时置信度应 > 0.5，实际 {}",
        verdict.belong_confidence
    );
}

/// 层 4-3：候选和所有选项都不相干时，应选「都不属于」
///
/// 注意：这条断言依赖模型能力，不是纯逻辑约束。Jev-Style 训练数据里
/// 有负样本，预期能判对；但如果实测发现它过于「总想选一个」，
/// 说明需要在渲染层加强「都不属于」的描述，而不是放宽测试。
#[tokio::test]
#[ignore = "需要 judge-decision feature + 本机 GGUF 模型"]
async fn gguf_backend_prefers_none_option_for_unrelated() {
    let Some(b) = backend() else {
        eprintln!("跳过：未找到 GGUF 模型");
        return;
    };
    let verdict = b.judge(&input_matching_nothing()).await.expect("推理失败");

    assert_eq!(
        verdict.belongs_to, None,
        "候选与所有选项无关时应选「都不属于」，实际选了 {:?}（reason: {}）",
        verdict.belongs_to, verdict.reason
    );
}

/// 层 4-4：相同输入两次调用结果一致（确定性）
///
/// `temperature` 只用于 softmax 缩放，不是采样温度——同一输入必须同输出。
/// 若这条不稳定，说明实现里混进了随机性（例如用了采样而不是读 logits）。
#[tokio::test]
#[ignore = "需要 judge-decision feature + 本机 GGUF 模型"]
async fn gguf_backend_is_deterministic() {
    let Some(b) = backend() else {
        eprintln!("跳过：未找到 GGUF 模型");
        return;
    };
    let input = input_matching_option_zero();
    let a = b.judge(&input).await.expect("第一次推理失败");
    let c = b.judge(&input).await.expect("第二次推理失败");

    assert_eq!(a.belongs_to, c.belongs_to, "同一输入两次调用选出了不同选项");
    assert!(
        (a.belong_confidence - c.belong_confidence).abs() < 1e-6,
        "同一输入两次调用的置信度不同：{} vs {}",
        a.belong_confidence,
        c.belong_confidence
    );
}
