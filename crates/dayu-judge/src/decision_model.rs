//! Jev-Style 决策模型后端（GGUF + `llama-cpp-2`）
//!
//! 把「候选文本 + 各候选球摘要」渲染成多选判定格式，用 slot logits 打分。
//!
//! # 渲染格式（`macjev-render-v1`）
//!
//! ```text
//! State:
//! <最近几轮对话>
//!
//! Question [choice]: <问题>
//! Options:
//! - 0: <摘要 0>
//! - 1: <摘要 1>
//! - 2: 不属于任何已有记忆
//! Judge each option:
//! 0: <摘要 0> ->
//! 1: <摘要 1> ->
//! 2: 不属于任何已有记忆 ->
//! ```
//!
//! 每个选项的分数 = 该选项 ` ->` 位置上的 `logit(" yes") - logit(" no")`，
//! `softmax(scores / T)` 后取 argmax。
//!
//! # 为什么分数是「yes 减 no」而不是直接分类
//!
//! 模型没有为「选项编号」训练分类头——它是被训练成在 ` ->` 之后
//! 回答 yes/no 的。所以 `yes - no` 的差值才是「这个选项成立的程度」。
//! 这是 Jev-Style 的核心机制，不是可以替换的实现细节。
//!
//! # 与规则后端的语义差异
//!
//! | 维度 | `RuleJudgeBackend` | `DecisionModelBackend` |
//! |:--|:--|:--|
//! | 判据 | 余弦 | 读文本 + 多选判定 |
//! | `should_judge` | 恒 `true` | 恒 `true` |
//! | `belong_confidence` | 最大余弦 | 选项概率 |
//! | 候选摘要 | 不需要 | **必需**（否则退化为 ID 比较） |
//!
//! `should_judge` 恒为 `true` 的理由：Jev-Style 的 choice 任务回答的是
//! 「归属哪个」，不回答「值不值得记」。后者由碎片判据
//! （`docs/01` 条目 2.11）负责，不该让决策模型越界。

use dayu_domain::error::JudgeError;
use dayu_domain::traits::JudgeBackend;
use dayu_domain::types::{
    BackendKind, DecisionModelConfig, JudgeCapabilities, JudgeInput, Verdict,
};
use dayu_embedding::gguf::{GgufConfig, GgufLogitScorer, SlotScoreRequest};
use std::sync::Arc;

/// 渲染用的固定片段
const SEG_STATE_HEAD: &str = "State:\n";
const SEG_STATE_TAIL: &str = "\n\n";
const SEG_QUESTION_HEAD: &str = "Question [choice]: ";
const SEG_OPTIONS_HEAD: &str = "\nOptions:\n";
const SEG_DASH: &str = "- ";
const SEG_NEWLINE: &str = "\n";
const SEG_JUDGE: &str = "Judge each option:\n";
const SEG_ARROW: &str = " ->";

/// Jev-Style 决策模型后端
pub struct DecisionModelBackend {
    inner: Arc<DecisionInner>,
}

/// 后端内部状态
struct DecisionInner {
    scorer: GgufLogitScorer,
    cfg: DecisionModelConfig,
}

impl DecisionModelBackend {
    /// 从配置加载模型
    ///
    /// # 失败情形
    ///
    /// - `enabled = false` → `JudgeError::BackendInit`（调用方应改回 `Rule`）
    /// - `model_path` 为空或文件不存在 → 同上
    /// - slot token 校验失败 → 同上（错 tokenizer 会让所有分数静默错误）
    pub fn from_config(cfg: &DecisionModelConfig) -> Result<Self, JudgeError> {
        if !cfg.enabled {
            return Err(JudgeError::BackendInit(
                "决策模型后端未启用（decision_model.enabled = false）".into(),
            ));
        }
        if cfg.model_path.as_os_str().is_empty() {
            return Err(JudgeError::BackendInit(
                "决策模型后端已启用但 decision_model.model_path 为空".into(),
            ));
        }

        let gguf_cfg = GgufConfig {
            model_path: cfg.model_path.clone(),
            colbert_dir: None,
            n_threads: cfg.n_threads,
            n_ctx: cfg.n_ctx,
            // 决策模型不做多向量，这个字段用不到；保留默认避免误导
            max_tokens: 0,
            n_gpu_layers: cfg.n_gpu_layers,
        };
        let scorer = GgufLogitScorer::new(gguf_cfg)
            .map_err(|e| JudgeError::BackendInit(format!("加载决策模型失败：{e}")))?;

        if cfg.verify_slot_tokens {
            verify_slot_tokens(&scorer, cfg)?;
        }

        Ok(Self {
            inner: Arc::new(DecisionInner {
                scorer,
                cfg: cfg.clone(),
            }),
        })
    }

    /// 与已有嵌入后端共享模型权重
    ///
    /// 适用于「嵌入和判别用同一个 GGUF」的场景——`llama.cpp` 的
    /// `LlamaBackend::init()` 是进程级一次性的，重复加载同一个模型
    /// 会浪费内存（0.8B Q8_0 约 800 MB）。
    pub fn from_embedding(
        backend: &dayu_embedding::gguf::GgufEmbeddingBackend,
        cfg: &DecisionModelConfig,
    ) -> Result<Self, JudgeError> {
        if !cfg.enabled {
            return Err(JudgeError::BackendInit(
                "决策模型后端未启用（decision_model.enabled = false）".into(),
            ));
        }
        let scorer = GgufLogitScorer::from_embedding(backend);
        if cfg.verify_slot_tokens {
            verify_slot_tokens(&scorer, cfg)?;
        }
        Ok(Self {
            inner: Arc::new(DecisionInner {
                scorer,
                cfg: cfg.clone(),
            }),
        })
    }
}

/// 校验 tokenizer 与 `readout_config.json` 的 slot token id 一致
///
/// 为什么必须校验：`" yes"` / `" no"` / `" ->"` 必须各自编码成**恰好一个**
/// token，且 id 匹配。不同 tokenizer 版本下它们可能变成两个 token，
/// 此时 slot 位置与 `yes - no` 的语义全错，但不会报错——只是分数变得
/// 无意义。启动时失败比运行时静默错误好。
fn verify_slot_tokens(scorer: &GgufLogitScorer, cfg: &DecisionModelConfig) -> Result<(), JudgeError> {
    for (text, want) in [
        (" yes", cfg.token_yes),
        (" no", cfg.token_no),
        (" ->", cfg.token_arrow),
    ] {
        let ids = scorer.tokenize_raw(text);
        if ids != [i32::try_from(want).unwrap_or(i32::MAX)] {
            return Err(JudgeError::BackendInit(format!(
                "tokenizer 与配置不一致：{text:?} 编码为 {ids:?}，配置期望 [{want}]"
            )));
        }
    }
    Ok(())
}

/// 渲染结果
#[derive(Debug, Clone)]
struct Rendered {
    /// 完整 token 序列
    ids: Vec<i32>,
    /// 每个选项的 ` ->` token 的绝对位置
    slots: Vec<usize>,
}

impl DecisionInner {
    /// 渲染输入
    ///
    /// # 分段编码
    ///
    /// 每个片段单独编码再拼接，而不是拼成一个大字符串再编码。
    /// 理由：`State:\n`、`- `、` ->` 这些标记 token 在边界处
    /// 若与相邻中文合并，会变成完全不同的 token，slot 位置就错位了。
    /// 参考实现（`jev_style_decision_gguf.py`）同样分段编码。
    fn render(&self, input: &JudgeInput) -> Rendered {
        // 状态段 = 最近对话 + 待判定文本
        //
        // 参考实现（`jev_style_decision_gguf.py` 的 README 示例）把「被分类的对象」
        // 放在 state 里，问题只是一个自然语言指令：
        //
        //   state   = {"ticket": "I was charged twice...", "customer_tier": "pro"}
        //   question= "Which team should handle this ticket?"
        //   options = {"billing": "payments, invoices, refunds", ...}
        //
        // 如果把候选文本塞进 question，模型读到的是一个「指令 + 引文」
        // 的混合体，与训练分布不符。实测这样会把「都不属于」的概率
        // 抬到 0.76（本该是球 1 明显匹配的输入）。
        let window = input.recent_window.join("\n");
        let state = truncate_state(
            &format!(
                "最近对话：\n{window}\n\n待判定文本：\n{}",
                input.candidate_text
            ),
            self.cfg.max_state_chars,
        );
        let question = "待判定文本与哪一条已有记忆记录的是同一件事？\
            \n\n注意：词汇相近但主题不同，不算同一件事。";

        // 选项：候选球摘要（按余弦降序取前 N）+ 「都不属于」
        let mut candidates: Vec<(&u64, &String, f32)> = input
            .candidate_summaries
            .iter()
            .filter_map(|(id, summary)| {
                let cos = input
                    .candidate_archetypes
                    .iter()
                    .find(|(cid, _)| cid == id)
                    .map_or(0.0, |(_, c)| *c);
                Some((&id.0, summary, cos))
            })
            .collect();
        candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
        candidates.truncate(self.cfg.max_options.saturating_sub(1));

        let mut option_texts: Vec<String> = candidates
            .iter()
            .enumerate()
            .map(|(i, (_, summary, _))| format!("{i}: {}", one_line(summary)))
            .collect();
        let none_index = option_texts.len();
        option_texts.push(format!(
            "{none_index}: {}（待判定文本与上述任何一条都不是同一件事）",
            self.cfg.none_option_label
        ));

        let mut ids: Vec<i32> = Vec::new();
        let tok = |seg: &str| self.scorer.tokenize_raw(seg);

        for seg in [
            SEG_STATE_HEAD,
            state.as_str(),
            SEG_STATE_TAIL,
            SEG_QUESTION_HEAD,
            question,
            SEG_OPTIONS_HEAD,
        ] {
            ids.extend(tok(seg));
        }
        for opt in &option_texts {
            ids.extend(tok(SEG_DASH));
            ids.extend(tok(opt));
            ids.extend(tok(SEG_NEWLINE));
        }
        ids.extend(tok(SEG_JUDGE));

        let mut slots = Vec::with_capacity(option_texts.len());
        for opt in &option_texts {
            ids.extend(tok(opt));
            ids.extend(tok(SEG_ARROW));
            // slot 是 " ->" 的**最后一个** token
            slots.push(ids.len() - 1);
            ids.extend(tok(SEG_NEWLINE));
        }

        Rendered { ids, slots }
    }

    /// 打分 → 概率
    ///
    /// 同步：调用方（`judge`）已经在 `spawn_blocking` 线程池里。
    fn probabilities(&self, rendered: &Rendered) -> Result<Vec<f64>, JudgeError> {
        let rows = [self.cfg.token_yes, self.cfg.token_no];
        let req = SlotScoreRequest {
            ids: &rendered.ids,
            slots: &rendered.slots,
            rows: &rows,
        };

        let scores = self
            .scorer
            .score_slots_blocking(req)
            .map_err(|e| JudgeError::BackendInit(format!("slot 打分失败：{e}")))?;

        if !scores.finite {
            return Err(JudgeError::BackendInit(
                "slot 打分出现 NaN/Inf——模型或输入异常".into(),
            ));
        }

        // 分数 = logit(yes) - logit(no)
        let raw: Vec<f64> = scores
            .scores
            .iter()
            .map(|pair| f64::from(pair[0]) - f64::from(pair[1]))
            .collect();

        // 校准温度：T ≤ 0 视为未校准（避免除零）
        let t = if self.cfg.temperature > 1e-6 {
            self.cfg.temperature
        } else {
            1.0
        };
        Ok(softmax(&raw.iter().map(|s| s / t).collect::<Vec<_>>()))
    }
}

#[async_trait::async_trait]
impl JudgeBackend for DecisionModelBackend {
    async fn judge(&self, input: &JudgeInput) -> Result<Verdict, JudgeError> {
        let inner = Arc::clone(&self.inner);
        // `render` 会分词（CPU），`probabilities` 会 decode（CPU）——
        // 整体放进 `spawn_blocking`，避免占死 tokio worker。
        let owned_input = input.clone();
        let result = tokio::task::spawn_blocking(move || {
            let rendered = inner.render(&owned_input);
            let probs = inner.probabilities(&rendered)?;
            Ok::<_, JudgeError>((rendered, probs, owned_input))
        })
        .await
        .map_err(|e| JudgeError::BackendInit(format!("spawn_blocking：{e}")))??;

        let (rendered, probs, owned_input) = result;
        Ok(build_verdict(&rendered, &probs, &owned_input))
    }

    fn backend_kind(&self) -> BackendKind {
        BackendKind::DecisionModel
    }

    /// 能产出 `reason`（附最高两个选项的概率），其余可选字段不能
    fn capabilities(&self) -> JudgeCapabilities {
        JudgeCapabilities {
            reason: true,
            ..JudgeCapabilities::default()
        }
    }
}

/// 概率 → `Verdict`
///
/// # 「都不属于」胜出时 `belong_confidence` 怎么填
///
/// 填**次优的已有选项概率**，不是 `1 - P(none)`。
///
/// 理由：`JudgeEngine` 用 `belong_confidence` 区分「归属已有球」与
/// 「灰区新建」，它的语义是「与已有记忆有多像」。`1 - P(none)` 包含了
/// 所有其他候选的概率之和，候选越多值越大——20 个候选各 0.02 时
/// 它能到 0.4，凭空把「完全不像」抬成「灰区」。用最大单选项概率则
/// 与候选数量无关，语义稳定。
fn build_verdict(rendered: &Rendered, probs: &[f64], input: &JudgeInput) -> Verdict {
    debug_assert_eq!(rendered.slots.len(), probs.len());

    let n_options = probs.len();
    let none_index = n_options.saturating_sub(1);

    let (best, &best_p) = probs
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map_or((none_index, &0.0), |(i, p)| (i, p));

    // 与渲染时同序：候选按余弦降序截断后编号
    let ordered_ids = ordered_candidate_ids(input);

    let (belongs_to, belong_confidence) = if best == none_index {
        // 「都不属于」胜出：归属置信度 = 最像的已有选项的概率
        let best_existing = probs
            .iter()
            .take(none_index)
            .copied()
            .fold(0.0_f64, f64::max);
        (None, best_existing)
    } else {
        let id = ordered_ids.get(best).copied();
        (id, best_p)
    };

    let mut top: Vec<(usize, f64)> = probs.iter().copied().enumerate().collect();
    top.sort_by(|a, b| b.1.total_cmp(&a.1));
    let reason = top
        .iter()
        .take(2)
        .map(|(i, p)| {
            let label = if *i == none_index {
                "都不属于".to_string()
            } else {
                ordered_ids
                    .get(*i)
                    .map_or_else(|| format!("选项{i}"), |id| format!("球{}", id.0))
            };
            format!("{label}={p:.3}")
        })
        .collect::<Vec<_>>()
        .join(" ");

    Verdict {
        // 决策模型不判断「值不值得记」——那是碎片判据的职责
        should_judge: true,
        offset_direction: String::new(),
        emotion_valence: 0.0,
        emotion_intensity: 0.0,
        hit_dimensions: Vec::new(),
        belongs_to,
        belong_confidence,
        reason,
    }
}

/// 渲染时用到的候选 ID 顺序（与 `DecisionInner::render` 完全一致）
fn ordered_candidate_ids(input: &JudgeInput) -> Vec<dayu_domain::types::BallId> {
    let mut candidates: Vec<(dayu_domain::types::BallId, f32)> = input
        .candidate_summaries
        .iter()
        .map(|(id, _)| {
            let cos = input
                .candidate_archetypes
                .iter()
                .find(|(cid, _)| cid == id)
                .map_or(0.0, |(_, c)| *c);
            (*id, cos)
        })
        .collect();
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    candidates.into_iter().map(|(id, _)| id).collect()
}

/// `softmax`（数值稳定版）
fn softmax(logits: &[f64]) -> Vec<f64> {
    if logits.is_empty() {
        return Vec::new();
    }
    let max = logits.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let exps: Vec<f64> = logits.iter().map(|x| (x - max).exp()).collect();
    let sum: f64 = exps.iter().sum();
    if sum <= 0.0 || !sum.is_finite() {
        // 退化情形：均匀分布（不 panic——上层会拿到无区分度的结果，
        // 但不会崩）
        return vec![1.0 / logits.len() as f64; logits.len()];
    }
    exps.into_iter().map(|e| e / sum).collect()
}

/// 单行化：把换行压成空格，避免摘要破坏渲染结构
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 截断 `State:` 段，**保留尾部**
///
/// 保留尾部而不是头部：最近几轮才是判定归属的直接语境。
/// 按 `char` 边界切，避免切碎 UTF-8。
fn truncate_state(s: &str, max_chars: usize) -> String {
    let n = s.chars().count();
    if n <= max_chars {
        return s.to_string();
    }
    s.chars().skip(n - max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn softmax_sums_to_one() {
        let p = softmax(&[1.0, 2.0, 3.0]);
        let sum: f64 = p.iter().sum();
        assert!((sum - 1.0).abs() < 1e-12);
        assert!(p[2] > p[1] && p[1] > p[0]);
    }

    #[test]
    fn softmax_handles_empty() {
        assert!(softmax(&[]).is_empty());
    }

    #[test]
    fn softmax_is_shift_invariant() {
        let a = softmax(&[0.0, 1.0, 2.0]);
        let b = softmax(&[100.0, 101.0, 102.0]);
        for (x, y) in a.iter().zip(&b) {
            assert!((x - y).abs() < 1e-12);
        }
    }

    #[test]
    fn truncate_state_keeps_tail() {
        assert_eq!(truncate_state("abcdef", 3), "def");
        assert_eq!(truncate_state("abc", 10), "abc");
        // UTF-8 边界：按字符切，不按字节
        assert_eq!(truncate_state("中文测试", 2), "测试");
    }

    #[test]
    fn one_line_flattens_whitespace() {
        assert_eq!(one_line("a\nb\tc"), "a b c");
    }

    /// 「都不属于」胜出时，`belong_confidence` 必须等于最像的已有选项概率，
    /// **不是** `1 - P(none)`。
    ///
    /// 这条锁的是 `docs/26` 第二层的「归属置信度语义」：候选数量不能
    /// 影响「像不像」的判定。
    #[test]
    fn none_wins_uses_best_existing_not_one_minus_none() {
        let rendered = Rendered {
            ids: vec![0; 4],
            slots: vec![1, 2, 3],
        };
        // 三个选项：球1=0.1，球2=0.2，none=0.7
        let probs = [0.1, 0.2, 0.7];
        let input = JudgeInput {
            candidate_text: "x".into(),
            candidate_summaries: vec![
                (dayu_domain::types::BallId(1), "a".into()),
                (dayu_domain::types::BallId(2), "b".into()),
            ],
            candidate_archetypes: vec![
                (dayu_domain::types::BallId(1), 0.9),
                (dayu_domain::types::BallId(2), 0.5),
            ],
            ..Default::default()
        };
        let v = build_verdict(&rendered, &probs, &input);
        assert!(v.belongs_to.is_none());
        assert!(
            (v.belong_confidence - 0.2).abs() < 1e-12,
            "应为最像的已有选项 0.2，实际 {}",
            v.belong_confidence
        );
    }

    /// 已有选项胜出时，`belongs_to` 与 `belong_confidence` 都来自该选项。
    #[test]
    fn existing_option_wins_maps_id_and_probability() {
        let rendered = Rendered {
            ids: vec![0; 3],
            slots: vec![1, 2],
        };
        // 两个选项：球2=0.8（余弦更高，排第 0），球1=0.2
        let probs = [0.8, 0.2];
        let input = JudgeInput {
            candidate_text: "x".into(),
            candidate_summaries: vec![
                (dayu_domain::types::BallId(1), "a".into()),
                (dayu_domain::types::BallId(2), "b".into()),
            ],
            candidate_archetypes: vec![
                (dayu_domain::types::BallId(1), 0.3),
                (dayu_domain::types::BallId(2), 0.9),
            ],
            ..Default::default()
        };
        let v = build_verdict(&rendered, &probs, &input);
        assert_eq!(v.belongs_to, Some(dayu_domain::types::BallId(2)));
        assert!((v.belong_confidence - 0.8).abs() < 1e-12);
    }

    /// 决策模型永远不丢弃：`should_judge` 恒 `true`。
    #[test]
    fn should_judge_is_always_true() {
        let rendered = Rendered {
            ids: vec![0; 2],
            slots: vec![1],
        };
        let v = build_verdict(&rendered, &[1.0], &JudgeInput::default());
        assert!(v.should_judge);
    }
}
