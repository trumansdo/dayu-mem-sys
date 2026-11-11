//! 判别器引擎：业务逻辑层
//!
//! 处理管线：
//! 1. 显著性检查 → 低于阈值直接丢弃
//! 2. 灰区判断 → 显著性在灰区标记 Tentative
//! 3. 归属检查 → 置信度高则挂已有球
//! 4. 兜底创建 → 以上都不满足则创建新球

use dayu_domain::traits::*;
use dayu_domain::types::*;
use dayu_domain::error::*;

/// 判别器引擎：业务逻辑层
pub struct JudgeEngine {
    /// 显著性阈值：低于此值丢弃
    significance_threshold: f64,
    /// 灰区下界：显著性在 [threshold, gray_zone) 标记 Tentative
    gray_zone_threshold: f64,
    /// 归属置信度阈值：高于此值挂已有球
    belong_confidence_threshold: f64,
}

impl JudgeEngine {
    /// 创建判别器引擎（使用默认阈值）
    pub fn new() -> Self {
        Self {
            significance_threshold: 0.3,
            gray_zone_threshold: 0.5,
            belong_confidence_threshold: 0.7,
        }
    }

    /// 自定义阈值
    pub fn with_thresholds(
        significance: f64,
        gray_zone: f64,
        belong_confidence: f64,
    ) -> Self {
        Self {
            significance_threshold: significance,
            gray_zone_threshold: gray_zone,
            belong_confidence_threshold: belong_confidence,
        }
    }

    /// 执行判别
    pub async fn judge(
        &self,
        backend: &dyn JudgeBackend,
        input: &JudgeInput,
    ) -> Result<JudgeResult, JudgeError> {
        let verdict = backend.judge(input).await?;
        Ok(self.process(verdict, input))
    }

    /// 处理 Verdict → JudgeResult
    fn process(&self, verdict: Verdict, input: &JudgeInput) -> JudgeResult {
        // 0. 起念闸门：`should_judge=false` 直接丢弃，不看显著性
        //
        // 它是判别器的第一道闸门（docs/01 条目 94）：模型说“这段不值得起念”，
        // 即使它给的显著性很高也必须尊重——否则闸门形同虚设，
        // 业务层就成了「只看数字不看语义」的计数器。
        if !verdict.should_judge {
            return JudgeResult::Discard {
                reason: verdict.reason,
            };
        }

        // 1. 显著性检查
        if verdict.significance < self.significance_threshold {
            return JudgeResult::Discard {
                reason: verdict.reason,
            };
        }

        // 2. 灰区判断
        let status = if verdict.significance < self.gray_zone_threshold {
            BallCreationStatus::Tentative
        } else {
            BallCreationStatus::Confirmed
        };

        // 3. 归属检查
        if let Some(belong_id) = verdict.belongs_to
            && verdict.belong_confidence >= self.belong_confidence_threshold
        {
            return JudgeResult::Attach {
                ball_id: belong_id,
                confidence: verdict.belong_confidence,
                significance: verdict.significance,
            };
        }

        // 4. 兜底创建新球
        JudgeResult::Create {
            significance: verdict.significance,
            status,
            reason: verdict.reason,
            embedding: input.candidate_embedding.clone(),
            text: input.candidate_text.clone(),
        }
    }
}

impl Default for JudgeEngine {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================
// VerdictPostProcessor
// ============================================================

/// Verdict 后处理器（当前透传，预留扩展点）
pub struct VerdictPostProcessor;

impl VerdictPostProcessor {
    pub fn new() -> Self {
        Self
    }

    /// 处理 Verdict（当前透传）
    pub fn process(&self, verdict: Verdict) -> Verdict {
        verdict
    }
}

impl Default for VerdictPostProcessor {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_verdict(
        significance: f64,
        belongs_to: Option<BallId>,
        belong_confidence: f64,
    ) -> Verdict {
        Verdict {
            should_judge: significance > 0.0,
            significance,
            offset_direction: String::new(),
            emotion_valence: 0.0,
            emotion_intensity: 0.0,
            hit_dimensions: vec![],
            belongs_to,
            belong_confidence,
            reason: "test".to_string(),
        }
    }

    #[test]
    fn post_processor_passthrough() {
        let processor = VerdictPostProcessor::new();
        let original = make_verdict(0.7, None, 0.0);
        let processed = processor.process(original.clone());
        assert_eq!(processed.significance, original.significance);
        assert_eq!(processed.reason, original.reason);
    }

    /// 固定返回一个 Verdict 的后端，用来把「业务规则层」和「模型」分开测。
    struct FixedBackend(Verdict);

    #[async_trait::async_trait]
    impl JudgeBackend for FixedBackend {
        async fn judge(&self, _input: &JudgeInput) -> Result<Verdict, JudgeError> {
            Ok(self.0.clone())
        }
        fn backend_kind(&self) -> BackendKind {
            BackendKind::Ort
        }
    }

    fn judge_input() -> JudgeInput {
        JudgeInput {
            candidate_text: "候选片段".to_string(),
            candidate_embedding: vec![0.1, 0.2],
            recent_window: vec![],
            candidate_archetypes: vec![],
        }
    }

    async fn run(verdict: Verdict) -> JudgeResult {
        JudgeEngine::new()
            .judge(&FixedBackend(verdict), &judge_input())
            .await
            .unwrap()
    }

    /// 条目 93「当前路径」：四步管线
    ///
    /// 显著性低于阈值 → 丢弃；灰区 → Tentative；归属置信度够 → 挂已有球；
    /// 其余 → 创建新球。四步的顺序不能变：先丢弃才谈得上灰区。
    #[tokio::test]
    async fn judge_pipeline_follows_four_steps() {
        // 1. 低于 0.3 → 丢弃
        let low = run(make_verdict(0.2, None, 0.0)).await;
        assert!(matches!(low, JudgeResult::Discard { .. }), "显著性 0.2 应丢弃: {low:?}");

        // 2. 灰区 [0.3, 0.5) → Tentative 新建
        let gray = run(make_verdict(0.4, None, 0.0)).await;
        match gray {
            JudgeResult::Create { status, .. } => {
                assert_eq!(status, BallCreationStatus::Tentative, "0.4 在灰区")
            }
            other => panic!("灰区应创建 Tentative 球: {other:?}"),
        }

        // 3. 显著性够 + 归属置信度 ≥ 0.7 → 挂已有球（不新建）
        let attach = run(make_verdict(0.9, Some(BallId(7)), 0.85)).await;
        match attach {
            JudgeResult::Attach { ball_id, .. } => assert_eq!(ball_id, BallId(7)),
            other => panic!("应归属球 7: {other:?}"),
        }

        // 4. 归属置信度不够 → 仍然新建
        let weak_belong = run(make_verdict(0.9, Some(BallId(7)), 0.5)).await;
        assert!(
            matches!(weak_belong, JudgeResult::Create { .. }),
            "归属置信度 0.5 < 0.7 不该挂已有球: {weak_belong:?}"
        );
    }

    /// 条目 94「Verdict 必填字段」：`should_judge` 是第一道闸门
    ///
    /// 它回答“这段候选值不值得起念”。`false` 时必须丢弃，哪怕模型同时给了
    /// 0.95 的显著性——否则闸门形同虚设。
    #[tokio::test]
    async fn should_judge_false_discards_even_with_high_significance() {
        let mut v = make_verdict(0.95, None, 0.0);
        v.should_judge = false;
        let r = run(v).await;
        assert!(
            matches!(r, JudgeResult::Discard { .. }),
            "should_judge=false 应丢弃，实际 {r:?}"
        );
    }

    /// 条目 100「业务规则层只读必填字段」
    ///
    /// `offset_direction` / `emotion_*` / `hit_dimensions` 这些可选字段
    /// 怎么变都不影响判定结果——业务层只读 significance / belongs_to /
    /// belong_confidence / reason。否则换一个模型、字段语义微调，规则层就跟着漂。
    #[tokio::test]
    async fn business_layer_ignores_optional_verdict_fields() {
        let mut a = make_verdict(0.8, None, 0.0);
        a.offset_direction = "上升".to_string();
        a.emotion_valence = 0.9;
        a.emotion_intensity = 0.8;
        a.hit_dimensions = vec!["偏好".to_string(), "事实".to_string()];

        let mut b = make_verdict(0.8, None, 0.0);
        b.offset_direction = String::new();
        b.emotion_valence = -0.9;
        b.emotion_intensity = 0.0;
        b.hit_dimensions = vec![];

        let ra = run(a).await;
        let rb = run(b).await;

        // 只比判定分支与关键数值
        match (ra, rb) {
            (
                JudgeResult::Create { significance: sa, status: ta, .. },
                JudgeResult::Create { significance: sb, status: tb, .. },
            ) => {
                assert_eq!(sa, sb);
                assert_eq!(ta, tb);
            }
            (x, y) => panic!("可选字段不同不该改变判定分支: {x:?} vs {y:?}"),
        }
    }
}
