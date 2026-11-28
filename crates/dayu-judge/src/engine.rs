//! 判别器引擎：业务逻辑层
//!
//! 处理管线（全部只看 `belong_confidence`，见 `docs/33` 12.15）：
//! 1. 起念闸门 → `should_judge=false` 直接丢弃
//! 2. 归属检查 → `belong_confidence ≥ belong_confidence_threshold` 挂已有球
//! 3. 灰区判断 → `belong_confidence ∈ [gray_zone_lower, threshold)` 建 Tentative
//! 4. 兜底创建 → 其余建 Confirmed
//!
//! **没有「显著性」这一档**：判别器只回答「要不要记、记到哪、多确定」，
//! 不回答「有多重」——后者只能事后由演化给出。

use dayu_domain::error::*;
use dayu_domain::traits::*;
use dayu_domain::types::*;

/// 判别器引擎：业务逻辑层
pub struct JudgeEngine {
    /// 灰区下界：`belong_confidence` 在 `[gray_zone_lower, belong_confidence_threshold)`
    /// 时建 Tentative 球——像已有记忆但不够确定，先挂起来等确认（条目 8.8）
    gray_zone_lower: f64,
    /// 归属置信度阈值：达到此值挂已有球
    belong_confidence_threshold: f64,
}

impl JudgeEngine {
    /// 创建判别器引擎（使用默认阈值：灰区下界 0.5、归属 0.7）
    pub fn new() -> Self {
        Self {
            gray_zone_lower: 0.5,
            belong_confidence_threshold: 0.7,
        }
    }

    /// 自定义阈值
    ///
    /// `gray_zone_lower` 必须小于 `belong_confidence_threshold`，否则灰区为空。
    /// 越界时夹到合法区间——阈值是「多确定才算归属」，0 会让所有候选都归属、
    /// 1 会让任何候选都无法归属，两端都是坏配置。
    pub fn with_thresholds(gray_zone_lower: f64, belong_confidence: f64) -> Self {
        let belong = belong_confidence.clamp(0.0, 1.0);
        let gray = gray_zone_lower.clamp(0.0, belong);
        Self {
            gray_zone_lower: gray,
            belong_confidence_threshold: belong,
        }
    }

    /// 执行判别
    pub async fn judge(&self, backend: &dyn JudgeBackend, input: &JudgeInput) -> Result<JudgeResult, JudgeError> {
        let verdict = backend.judge(input).await?;
        Ok(self.process(verdict, input))
    }

    /// 处理 Verdict → JudgeResult
    fn process(&self, verdict: Verdict, input: &JudgeInput) -> JudgeResult {
        // 0. 起念闸门：`should_judge=false` 直接丢弃
        //
        // 它是判别器的第一道闸门（docs/01 条目 94）：模型说「这段不值得起念」，
        // 就必须尊重——否则闸门形同虚设，业务层就成了只看数字的计数器。
        if !verdict.should_judge {
            return JudgeResult::Discard {
                reason: verdict.reason,
            };
        }

        // 1. 归属检查：足够确定就挂到已有球，不新建
        if let Some(belong_id) = verdict.belongs_to
            && verdict.belong_confidence >= self.belong_confidence_threshold
        {
            return JudgeResult::Attach {
                ball_id: belong_id,
                confidence: verdict.belong_confidence,
            };
        }

        // 2. 灰区判断：像已有记忆但不够确定 → 先建 Tentative，等确认后转正
        let status = if verdict.belong_confidence >= self.gray_zone_lower {
            BallCreationStatus::Tentative
        } else {
            BallCreationStatus::Confirmed
        };

        // 3. 兜底创建新球
        JudgeResult::Create {
            status,
            reason: verdict.reason,
            embedding: input
                .candidate_embedding
                .clone(),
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

    fn make_verdict(should_judge: bool, belongs_to: Option<BallId>, belong_confidence: f64) -> Verdict {
        Verdict {
            should_judge,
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
        let original = make_verdict(true, None, 0.0);
        let processed = processor.process(original.clone());
        assert_eq!(processed.belong_confidence, original.belong_confidence);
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
            candidate_summaries: vec![],
        }
    }

    async fn run(verdict: Verdict) -> JudgeResult {
        JudgeEngine::new()
            .judge(&FixedBackend(verdict), &judge_input())
            .await
            .unwrap()
    }

    /// 四步管线：全部只看 `belong_confidence`
    ///
    /// `should_judge=false` → 丢弃；置信度 ≥ 0.7 → 归属；[0.5, 0.7) → Tentative；
    /// < 0.5 → Confirmed。顺序不能变：先过闸门才谈得上后面三档。
    #[tokio::test]
    async fn judge_pipeline_follows_four_steps() {
        // 1. 闸门关闭 → 丢弃
        let low = run(make_verdict(false, None, 0.9)).await;
        assert!(matches!(low, JudgeResult::Discard { .. }), "should_judge=false 应丢弃: {low:?}");

        // 2. 置信度 [0.5, 0.7) → Tentative 新建
        let gray = run(make_verdict(true, None, 0.6)).await;
        match gray {
            JudgeResult::Create { status, .. } => {
                assert_eq!(status, BallCreationStatus::Tentative, "0.6 在灰区")
            }
            other => panic!("灰区应创建 Tentative 球: {other:?}"),
        }

        // 3. 置信度 ≥ 0.7 且有归属目标 → 挂已有球
        let attach = run(make_verdict(true, Some(BallId(7)), 0.85)).await;
        match attach {
            JudgeResult::Attach { ball_id, .. } => assert_eq!(ball_id, BallId(7)),
            other => panic!("应归属球 7: {other:?}"),
        }

        // 4. 置信度 < 0.5 → Confirmed 新建（跨领域内容也走这条）
        let fresh = run(make_verdict(true, None, 0.2)).await;
        match fresh {
            JudgeResult::Create { status, .. } => {
                assert_eq!(status, BallCreationStatus::Confirmed, "0.2 < 0.5 应确认新建")
            }
            other => panic!("应确认新建: {other:?}"),
        }
    }

    /// 跨领域内容必须能建球
    ///
    /// 「一个人难道终生只能记忆相似的内容？」——与已有记忆都不像（置信度 0）
    /// 正是最该记住的新东西，不该被任何阈值挡掉。
    #[tokio::test]
    async fn cross_domain_content_creates_ball() {
        let r = run(make_verdict(true, None, 0.0)).await;
        match r {
            JudgeResult::Create { status, .. } => assert_eq!(status, BallCreationStatus::Confirmed),
            other => panic!("跨领域内容必须建球: {other:?}"),
        }
    }

    /// 条目 94「Verdict 必填字段」：`should_judge` 是第一道闸门
    ///
    /// 它回答「这段候选值不值得起念」。`false` 时必须丢弃，哪怕归属置信度
    /// 高达 0.95——否则闸门形同虚设。
    #[tokio::test]
    async fn should_judge_false_discards() {
        let r = run(make_verdict(false, Some(BallId(3)), 0.95)).await;
        assert!(matches!(r, JudgeResult::Discard { .. }), "should_judge=false 应丢弃，实际 {r:?}");
    }

    /// 条目 100「业务规则层只读必填字段」
    ///
    /// `offset_direction` / `emotion_*` / `hit_dimensions` 这些可选字段
    /// 怎么变都不影响判定结果——业务层只读 should_judge / belongs_to /
    /// belong_confidence / reason。否则换一个模型、字段语义微调，规则层就跟着漂。
    #[tokio::test]
    async fn business_layer_ignores_optional_verdict_fields() {
        let mut a = make_verdict(true, None, 0.3);
        a.offset_direction = "上升".to_string();
        a.emotion_valence = 0.9;
        a.emotion_intensity = 0.8;
        a.hit_dimensions = vec!["偏好".to_string(), "事实".to_string()];

        let mut b = make_verdict(true, None, 0.3);
        b.offset_direction = String::new();
        b.emotion_valence = -0.9;
        b.emotion_intensity = 0.0;
        b.hit_dimensions = vec![];

        let ra = run(a).await;
        let rb = run(b).await;

        // 只比判定分支
        match (ra, rb) {
            (
                JudgeResult::Create { status: ta, .. },
                JudgeResult::Create { status: tb, .. },
            ) => assert_eq!(ta, tb),
            (x, y) => panic!("可选字段不同不该改变判定分支: {x:?} vs {y:?}"),
        }
    }
}
