//! 诊断工具：换几种输入，看模型概率怎么变
//!
//! 这不是测试，是调参用的探针。用途：确定「候选文本放 State 还是 Question」
//! 「问题怎么问」「都不属于怎么描述」这三件事对概率的影响。
//!
//! ```bash
//! ./build.sh example-decision
//! ```
//!
//! 没有 `decision-model` feature 时编译出一个只打印提示的 `main`——
//! 否则 `cargo clippy --workspace` 会因为「找不到 main」失败。

#[cfg(feature = "decision-model")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use dayu_domain::traits::JudgeBackend;
    use dayu_domain::types::{BallId, DecisionModelConfig, JudgeInput};
    use dayu_judge::DecisionModelBackend;

    let path = std::env::var("DAYU_DECISION_MODEL").unwrap_or_else(|_| {
        r"E:\dev_data\huggingface_models\chaoliangUNSW\Jev-Style-0.8B-Decision-v3-GGUF\Jev-Style-0.8B-Decision-v3-Q4_K_M.gguf"
            .to_string()
    });
    let cfg = DecisionModelConfig {
        enabled: true,
        model_path: path.into(),
        n_ctx: 2048,
        n_threads: 4,
        ..DecisionModelConfig::default()
    };
    let backend = DecisionModelBackend::from_config(&cfg)?;

    let cases: [(&str, JudgeInput); 2] = [
        (
            "明显匹配球 1",
            JudgeInput {
                candidate_text: "支付网关连接池耗尽，上游超时三秒以上就复现。".into(),
                candidate_embedding: vec![],
                recent_window: vec!["我们在排查一个线上故障。".into()],
                candidate_archetypes: vec![(BallId(1), 0.95), (BallId(2), 0.10)],
                candidate_summaries: vec![
                    (BallId(1), "支付网关连接池在超时场景下耗尽".into()),
                    (BallId(2), "前端按钮颜色调整".into()),
                ],
            },
        ),
        (
            "与两者都无关",
            JudgeInput {
                candidate_text: "今天中午吃了番茄炒蛋和米饭。".into(),
                candidate_embedding: vec![],
                recent_window: vec!["我们在排查一个线上故障。".into()],
                candidate_archetypes: vec![(BallId(1), 0.05), (BallId(2), 0.02)],
                candidate_summaries: vec![
                    (BallId(1), "支付网关连接池在超时场景下耗尽".into()),
                    (BallId(2), "前端按钮颜色调整".into()),
                ],
            },
        ),
    ];

    let rt = tokio::runtime::Runtime::new()?;
    for (label, input) in cases {
        let v = rt.block_on(backend.judge(&input))?;
        println!("=== {label} ===");
        println!("  belongs_to = {:?}", v.belongs_to);
        println!("  confidence = {:.3}", v.belong_confidence);
        println!("  reason     = {}", v.reason);
    }
    Ok(())
}

#[cfg(not(feature = "decision-model"))]
fn main() {
    eprintln!("需要开启 `decision-model` feature：cargo run -p dayu-judge --features decision-model --example probe_decision");
}
