//! 纯规则判别后端（`docs/01` 条目 99 / 149）
//!
//! 不加载任何模型：只用「候选片段与已有球的余弦」这一条信号做判定。
//!
//! 为什么需要它：
//! - 没有嵌入模型时也能跑完整流程（评测、冒烟、单元测试）
//! - 作为 `Ort` 后端的对照组——如果规则后端与模型后端的判定一致率足够高，
//!   说明这个场景不需要模型，可以省掉几十 MB 的依赖
//!
//! 它和 `Ort` 的差别不是「有没有嵌入」：嵌入来自 `EmbeddingBackend`，两者共用。
//! 差别是 `Ort` 还会加载判别模型本身。

use dayu_domain::error::JudgeError;
use dayu_domain::traits::JudgeBackend;
use dayu_domain::types::{BackendKind, JudgeCapabilities, JudgeInput, Verdict};

/// 纯规则判别后端
///
/// 只输出 `belong_confidence`（与最像的已有球的余弦）和 `belongs_to`。
/// 三档判定（归属 / 灰区新建 / 确认新建）由 `JudgeEngine` 按
/// `belong_confidence` 决定，见 `docs/33` 12.15。
#[derive(Debug, Clone, Copy, Default)]
pub struct RuleJudgeBackend;

impl RuleJudgeBackend {
    /// 构造（无参数：阈值全部上移到 `JudgeEngine`）
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl JudgeBackend for RuleJudgeBackend {
    async fn judge(&self, input: &JudgeInput) -> Result<Verdict, JudgeError> {
        // 候选是「已有球里最像的几条」。余弦本身就是归属置信度：
        // 越像越确定「说的是同一条记忆」。规则后端没有语义能力判断「值不值得记」，
        // 所以 `should_judge` 恒为 true——闸门留给模型后端（条目 94）。
        let (max_cos, best) = input
            .candidate_archetypes
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, sim)| (f64::from(*sim), Some(*id)))
            .unwrap_or((0.0, None));

        Ok(Verdict {
            should_judge: true,
            // 条目 97：规则后端不产出这些可选字段，用空值而不是编造
            offset_direction: String::new(),
            emotion_valence: 0.0,
            emotion_intensity: 0.0,
            hit_dimensions: Vec::new(),
            belongs_to: best,
            belong_confidence: max_cos,
            reason: String::new(),
        })
    }

    fn backend_kind(&self) -> BackendKind {
        BackendKind::Rule
    }

    /// 条目 97：四个可选字段一个都不产出
    ///
    /// 显式写出来而不是靠默认值——这个后端「不能产出情绪/偏移/维度/理由」
    /// 是设计事实，不是实现遗漏。
    fn capabilities(&self) -> JudgeCapabilities {
        JudgeCapabilities::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_domain::types::BallId;

    fn input(cands: Vec<(BallId, f32)>) -> JudgeInput {
        JudgeInput {
            candidate_text: "候选".into(),
            candidate_embedding: vec![0.5; 8],
            recent_window: Vec::new(),
            candidate_archetypes: cands,
            candidate_summaries: Vec::new(),
        }
    }

    #[tokio::test]
    async fn no_candidate_is_a_new_thought() {
        let v = RuleJudgeBackend::new()
            .judge(&input(Vec::new()))
            .await
            .unwrap();
        assert!(v.should_judge);
        assert_eq!(v.belong_confidence, 0.0);
        assert!(v.belongs_to.is_none());
    }

    #[tokio::test]
    async fn near_duplicate_reports_high_belong_confidence() {
        let v = RuleJudgeBackend::new()
            .judge(&input(vec![(BallId(3), 0.95), (BallId(7), 0.4)]))
            .await
            .unwrap();
        assert_eq!(v.belongs_to, Some(BallId(3)));
        assert!(v.should_judge, "规则后端不做「值不值得记」的判断，闸门恒开");
        assert!((v.belong_confidence - 0.95).abs() < 1e-6);
    }

    #[tokio::test]
    async fn unrelated_candidate_reports_low_belong_confidence() {
        let v = RuleJudgeBackend::new()
            .judge(&input(vec![(BallId(1), 0.2)]))
            .await
            .unwrap();
        assert!(v.should_judge);
        assert!((v.belong_confidence - 0.2).abs() < 1e-6);
        assert_eq!(v.belongs_to, Some(BallId(1)), "最像的候选总是报出来，是否归属由引擎决定");
    }

    #[tokio::test]
    async fn no_candidates_yields_zero_confidence() {
        let v = RuleJudgeBackend::new()
            .judge(&input(vec![]))
            .await
            .unwrap();
        assert!(v.should_judge);
        assert!(v.belongs_to.is_none());
        assert_eq!(v.belong_confidence, 0.0);
    }

    #[test]
    fn declares_no_optional_capabilities() {
        let caps = RuleJudgeBackend::new().capabilities();
        assert!(!caps.emotion && !caps.offset_direction);
        assert!(!caps.hit_dimensions && !caps.reason);
    }
}
