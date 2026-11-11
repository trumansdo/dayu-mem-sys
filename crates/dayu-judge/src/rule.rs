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

/// 归属阈值：与已有球余弦超过它，就认为「说的是同一条记忆」
const BELONG_COSINE: f64 = 0.90;
/// 无候选时的默认显著性：全新话题，值得起念
const NO_CANDIDATE_SIGNIFICANCE: f64 = 0.5;

/// 纯规则判别后端
#[derive(Debug, Default, Clone, Copy)]
pub struct RuleJudgeBackend;

impl RuleJudgeBackend {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl JudgeBackend for RuleJudgeBackend {
    async fn judge(&self, input: &JudgeInput) -> Result<Verdict, JudgeError> {
        // 候选是「已有球里最像的几条」。余弦越低，说明这条候选越不像已知记忆，
        // 越值得起一个新念——所以显著性取 `1 - max_cos`。
        let max_cos = input
            .candidate_archetypes
            .iter()
            .map(|(_, sim)| f64::from(*sim))
            .fold(0.0_f64, f64::max);

        let (significance, belongs_to, belong_confidence) = if input.candidate_archetypes.is_empty()
        {
            (NO_CANDIDATE_SIGNIFICANCE, None, 0.0)
        } else if max_cos >= BELONG_COSINE {
            // 几乎就是已有记忆的另一种说法：不起新念，归属给它
            let best = input
                .candidate_archetypes
                .iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(id, _)| *id);
            (0.0, best, max_cos)
        } else {
            (1.0 - max_cos, None, 0.0)
        };

        Ok(Verdict {
            should_judge: significance > 0.0,
            significance,
            // 条目 97：规则后端不产出这些可选字段，用空值而不是编造
            offset_direction: String::new(),
            emotion_valence: 0.0,
            emotion_intensity: 0.0,
            hit_dimensions: Vec::new(),
            belongs_to,
            belong_confidence,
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
        }
    }

    #[tokio::test]
    async fn no_candidate_is_a_new_thought() {
        let v = RuleJudgeBackend::new().judge(&input(Vec::new())).await.unwrap();
        assert!(v.should_judge);
        assert_eq!(v.significance, NO_CANDIDATE_SIGNIFICANCE);
        assert!(v.belongs_to.is_none());
    }

    #[tokio::test]
    async fn near_duplicate_belongs_to_existing_ball() {
        let v = RuleJudgeBackend::new()
            .judge(&input(vec![(BallId(3), 0.95), (BallId(7), 0.4)]))
            .await
            .unwrap();
        assert_eq!(v.belongs_to, Some(BallId(3)));
        assert!(!v.should_judge, "几乎是同一条记忆，不该起新念");
        assert!((v.belong_confidence - 0.95).abs() < 1e-6);
    }

    #[tokio::test]
    async fn unrelated_candidate_is_significant() {
        let v = RuleJudgeBackend::new()
            .judge(&input(vec![(BallId(1), 0.2)]))
            .await
            .unwrap();
        assert!(v.should_judge);
        assert!((v.significance - 0.8).abs() < 1e-6, "1 - 0.2");
        assert!(v.belongs_to.is_none());
    }

    #[test]
    fn declares_no_optional_capabilities() {
        let caps = RuleJudgeBackend::new().capabilities();
        assert!(!caps.emotion && !caps.offset_direction);
        assert!(!caps.hit_dimensions && !caps.reason);
    }
}
