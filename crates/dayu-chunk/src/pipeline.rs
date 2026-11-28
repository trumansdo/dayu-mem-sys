//! 全流程编排：分档 → 切句 → 嵌入 → 边界 → 合并 → 截断。
//!
//! 对外只有一个入口 [`chunk_text`]。调用方只需给出「文本 + 来源」，
//! 分档、切分、索引球构造全部在这里完成——这样不同宿主（dsh / pi / 任意
//! agent）接入时切分质量一致，不会各写一套。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use dayu_domain::traits::EmbeddingBackend;

use crate::boundary::cohesion;
use crate::config::ChunkConfig;
use crate::error::ChunkError;
use crate::merge::{Segment, build_segments};
use crate::sentence::split_sentences;
use crate::strategies::window_minima::{WindowMinimaConfig, split_by_window_minima};
use crate::tier::{IndexBall, Tier, TierConfig, build_index_ball, classify, information_density};

/// 信息密度低于此值判为「过渡语」，不归档。
///
/// 只对 短档和中档 生效。长档 长文本整体密度通常合格，超大档 走索引球路径。
pub const MIN_INFORMATION_DENSITY: f32 = 0.3;

pub use crate::config::MIN_COHESION;

/// 未归档的原因。返回给调用方**仅供观测**，不需要处理。
#[derive(Debug, Clone, PartialEq)]
pub enum Skipped {
    /// 碎片档：长度 ≤ 20 字符。
    Fragment,
    /// 信息密度过低（过渡语）。
    LowDensity(f32),
    /// 切句后没有任何句子。
    Empty,
}

/// 切分结果。
#[derive(Debug)]
pub struct ChunkOutcome {
    /// 命中的长度档位。
    pub tier: Tier,
    /// 待归档的段。超大档 时只有一个「索引球段」。
    pub segments: Vec<Segment>,
    /// 超大档 的索引球（含冷存储回源键）。
    pub index_ball: Option<IndexBall>,
    /// 未归档的原因；`Some` 时 `segments` 为空。
    pub skipped: Option<Skipped>,
    /// 内聚度低于 [`MIN_COHESION`] 的段数。**只观测，不阻断**——
    /// 切分不可能 100% 达标，这个数字用来判断阈值是否需要调整。
    pub low_cohesion_segments: usize,
}

impl ChunkOutcome {
    fn skipped(tier: Tier, reason: Skipped) -> Self {
        Self {
            tier,
            segments: Vec::new(),
            index_ball: None,
            skipped: Some(reason),
            low_cohesion_segments: 0,
        }
    }

    /// 是否有东西要归档。
    pub fn has_output(&self) -> bool {
        !self.segments.is_empty()
    }
}

/// 把任意长度文本切成可注入大禹的段。
///
/// `source` 是来源标识（工具名 / 角色 / 路径），只用于 超大档 索引球和冷存储键。
///
/// 嵌入调用次数：**1 次/动作**（`embed_batch` 一次性嵌入全部句子），
/// 不是 1 次/句子。
/// 切分策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChunkStrategy {
    /// 自研：稀疏语义边界 + 区间内长度装填。
    ///
    /// 11 个语料实测均值（docs/33 12.2）：段内聚度 86.7%、段间区分度 92.7%，
    /// 四类策略里最高。
    #[default]
    Boundary,
    /// julienne 移植：窗口嵌入 + savgol 平滑 + 局部极小。
    ///
    /// 均值 74.9% / 83.8%。文档类上偶尔更好，但对话、异常栈上明显更差，
    /// 且嵌入次数是 Boundary 的两倍。
    WindowMinima,
}

/// 按默认策略（[`ChunkStrategy::Boundary`]）切分。
pub async fn chunk_text(
    text: &str,
    backend: &dyn EmbeddingBackend,
    cfg: &ChunkConfig,
    tier_cfg: &TierConfig,
    source: &str,
) -> Result<ChunkOutcome, ChunkError> {
    chunk_text_with(text, backend, cfg, tier_cfg, source, ChunkStrategy::default()).await
}

/// 按指定策略切分。
pub async fn chunk_text_with(
    text: &str,
    backend: &dyn EmbeddingBackend,
    cfg: &ChunkConfig,
    tier_cfg: &TierConfig,
    source: &str,
    strategy: ChunkStrategy,
) -> Result<ChunkOutcome, ChunkError> {
    cfg.validate()?;
    tier_cfg.validate()?;

    // 按文体自动调 theta_break。文言句内语义跨度大，用现代白话的 0.5 会漏切。
    // 只影响 Boundary 策略——julienne 不读 theta_break。
    let effective_cfg = if cfg.auto_theta_break && strategy == ChunkStrategy::Boundary {
        let kind = crate::script::detect_script(text);
        let mut c = cfg.clone();
        c.theta_break = kind.recommended_theta_break();
        tracing::debug!(
            script = ?kind,
            theta_break = c.theta_break,
            "按文体调整 theta_break"
        );
        c
    } else {
        cfg.clone()
    };
    let cfg = &effective_cfg;

    let tier = classify(text, tier_cfg);

    // 碎片档：碎片。不归档——「好」「继续」「第2条」进图只会污染起始球选择。
    // 碎片：不归档——「好」「继续」「第2条」进图只会污染起始球选择。
    //
    // 判据不是 `tier == Fragment`（那只是长度 ≤ 20）：20 字符的
    // 「什么是 MVCC」该建球，16 字符的「好的，我明白了」不该。
    // 真正的判据在 `fragment::is_fragment`——四层递进，每层都做窄。
    if let Some(reason) = crate::fragment::is_fragment(text, &tier_cfg.fragment) {
        tracing::debug!(reason = reason.as_str(), "碎片，不归档");
        return Ok(ChunkOutcome::skipped(tier, Skipped::Fragment));
    }

    // 超大档：正文不入图，只入索引球。
    if tier.index_only() {
        let ball = build_index_ball(source, text, &cold_key(source, text));
        let embedding = backend
            .embed(&ball.text)
            .await?;
        let segment = Segment {
            text: ball.text.clone(),
            sentences: 0..1,
            embedding,
            fragment: false,
            embed_text: None,
        };
        return Ok(ChunkOutcome {
            tier,
            segments: vec![segment],
            index_ball: Some(ball),
            skipped: None,
            low_cohesion_segments: 0,
        });
    }

    // 过渡语过滤：长度合格但零信息。
    let density = information_density(text);
    if matches!(tier, Tier::Short | Tier::Medium) && density < MIN_INFORMATION_DENSITY {
        return Ok(ChunkOutcome::skipped(tier, Skipped::LowDensity(density)));
    }

    let sentences = split_sentences(text, cfg);
    if sentences.is_empty() {
        return Ok(ChunkOutcome::skipped(tier, Skipped::Empty));
    }

    let texts: Vec<String> = sentences
        .iter()
        .map(|s| s.text.clone())
        .collect();
    let embeddings = backend
        .embed_batch(&texts)
        .await?;
    if embeddings.len() != sentences.len() {
        return Err(ChunkError::Invariant(format!("嵌入数量 {} ≠ 句子数 {}", embeddings.len(), sentences.len())));
    }

    let mut segments = match strategy {
        // Boundary 的段嵌入是句嵌入的归一化均值，不需要额外调用。
        ChunkStrategy::Boundary => build_segments(&sentences, &embeddings, cfg),
        ChunkStrategy::WindowMinima => {
            let mut segs = split_by_window_minima(&sentences, backend, cfg, &WindowMinimaConfig::default()).await?;
            // julienne 只嵌入窗口，不产出段嵌入，这里补齐。
            if !segs.is_empty() {
                let seg_texts: Vec<String> = segs
                    .iter()
                    .map(|s| s.text.clone())
                    .collect();
                let seg_embs = backend
                    .embed_batch(&seg_texts)
                    .await?;
                if seg_embs.len() != segs.len() {
                    return Err(ChunkError::Invariant(format!("段嵌入数量 {} ≠ 段数 {}", seg_embs.len(), segs.len())));
                }
                for (seg, emb) in segs.iter_mut().zip(seg_embs) {
                    seg.embedding = emb;
                }
            }
            segs
        }
    };

    // overlap 改变了嵌入输入：上面的段嵌入都是按 `text` 算的，
    // 开了 overlap 后必须用 `embed_input()`（上段尾 + 本段）重算。
    if cfg.overlap_chars > 0 && !segments.is_empty() {
        let inputs: Vec<String> = segments
            .iter()
            .map(|s| s.embed_input().to_string())
            .collect();
        let embs = backend
            .embed_batch(&inputs)
            .await?;
        if embs.len() != segments.len() {
            return Err(ChunkError::Invariant(format!("overlap 段嵌入数量 {} ≠ 段数 {}", embs.len(), segments.len())));
        }
        for (seg, emb) in segments.iter_mut().zip(embs) {
            seg.embedding = emb;
        }
    }
    let low_cohesion_segments = segments
        .iter()
        .filter(|seg| {
            let slice = &embeddings[seg.sentences.clone()];
            cohesion(slice) < MIN_COHESION
        })
        .count();

    Ok(ChunkOutcome {
        tier,
        segments,
        index_ball: None,
        skipped: None,
        low_cohesion_segments,
    })
}

/// 批量切分：把 N 个文本的句子编码合并成一次 `embed_batch`
///
/// # 为什么需要
///
/// [`chunk_text`] 每调用一次就 `embed_batch` 一次。归档 500 轮对话时，
/// 每轮一个 HTTP 往返，实测占归档总耗时 75% 以上（`docs/37` §六）。
/// 批量版把所有句子收集起来一次编码，往返次数从 N 降到 1–2。
///
/// # 只优化 [`ChunkStrategy::Boundary`]
///
/// [`ChunkStrategy::WindowMinima`] 内部要按窗口重复嵌入（嵌入次数是
/// Boundary 的两倍），且窗口切分依赖逐段结果，无法跨文本合并。
/// 遇到它时逐条走 [`chunk_text_with`] 原路径。
///
/// # 顺序保证
///
/// 返回的 `Vec<ChunkOutcome>` 与输入 `texts` 一一对应，长度相等。
///
/// # 分档与过滤逐条独立
///
/// 碎片档、信息密度、文体检测都是**逐文本**判断的，批量化只合并
/// 「嵌入」这一步，不改变任何切分决策。
pub async fn chunk_text_batch(
    texts: &[&str],
    backend: &dyn EmbeddingBackend,
    cfg: &ChunkConfig,
    tier_cfg: &TierConfig,
    source: &str,
) -> Result<Vec<ChunkOutcome>, ChunkError> {
    cfg.validate()?;
    tier_cfg.validate()?;
    if texts.is_empty() {
        return Ok(Vec::new());
    }

    // ---- 阶段 1：分类 + 切句，收集全部句子 ----

    /// 每个文本的中间状态
    enum Plan {
        /// 已终结（碎片 / 低密度 / 空 / 索引球），不需要句子嵌入
        Done(Box<ChunkOutcome>),
        /// 需要句子嵌入；`(句子, 该文本的配置, 档位)`
        Sentences(Vec<crate::sentence::Sentence>, ChunkConfig, Tier),
    }

    let mut plans: Vec<Plan> = Vec::with_capacity(texts.len());
    let mut all_sentences: Vec<String> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::with_capacity(texts.len());

    for text in texts {
        let effective_cfg = if cfg.auto_theta_break {
            let kind = crate::script::detect_script(text);
            let mut c = cfg.clone();
            c.theta_break = kind.recommended_theta_break();
            c
        } else {
            cfg.clone()
        };

        let tier = classify(text, tier_cfg);

        if crate::fragment::is_fragment(text, &tier_cfg.fragment).is_some() {
            plans.push(Plan::Done(Box::new(ChunkOutcome::skipped(tier, Skipped::Fragment))));
            spans.push((0, 0));
            continue;
        }

        if tier.index_only() {
            // 索引球只嵌一行摘要，量少，逐条嵌入
            let ball = build_index_ball(source, text, &cold_key(source, text));
            let embedding = backend
                .embed(&ball.text)
                .await?;
            let segment = Segment {
                text: ball.text.clone(),
                sentences: 0..1,
                embedding,
                fragment: false,
                embed_text: None,
            };
            plans.push(Plan::Done(Box::new(ChunkOutcome {
                tier,
                segments: vec![segment],
                index_ball: Some(ball),
                skipped: None,
                low_cohesion_segments: 0,
            })));
            spans.push((0, 0));
            continue;
        }

        let density = information_density(text);
        if matches!(tier, Tier::Short | Tier::Medium) && density < MIN_INFORMATION_DENSITY {
            plans.push(Plan::Done(Box::new(ChunkOutcome::skipped(
                tier,
                Skipped::LowDensity(density),
            ))));
            spans.push((0, 0));
            continue;
        }

        let sentences = split_sentences(text, &effective_cfg);
        if sentences.is_empty() {
            plans.push(Plan::Done(Box::new(ChunkOutcome::skipped(tier, Skipped::Empty))));
            spans.push((0, 0));
            continue;
        }

        let start = all_sentences.len();
        all_sentences.extend(sentences.iter().map(|s| s.text.clone()));
        spans.push((start, all_sentences.len()));
        plans.push(Plan::Sentences(sentences, effective_cfg, tier));
    }

    // ---- 阶段 2：一次批量嵌入全部句子 ----

    let t_embed = std::time::Instant::now();
    let all_embeddings = if all_sentences.is_empty() {
        Vec::new()
    } else {
        let embs = backend
            .embed_batch(&all_sentences)
            .await?;
        if embs.len() != all_sentences.len() {
            return Err(ChunkError::Invariant(format!(
                "嵌入数量 {} ≠ 句子数 {}",
                embs.len(),
                all_sentences.len()
            )));
        }
        embs
    };

    // ---- 阶段 3：逐文本组装段（嵌入复用阶段 2 的结果）----

    tracing::info!(
        sentences = all_sentences.len(),
        texts = texts.len(),
        embed_ms = t_embed.elapsed().as_millis(),
        "chunk_text_batch 阶段耗时"
    );

    let mut outcomes: Vec<ChunkOutcome> = Vec::with_capacity(texts.len());
    for (plan, (start, end)) in plans.into_iter().zip(spans) {
        let (sentences, effective_cfg, tier) = match plan {
            Plan::Done(o) => {
                outcomes.push(*o);
                continue;
            }
            Plan::Sentences(s, c, t) => (s, c, t),
        };
        let embeddings = &all_embeddings[start..end];
        let segments = build_segments(&sentences, embeddings, &effective_cfg);
        let low_cohesion_segments = segments
            .iter()
            .filter(|seg| {
                let slice = &embeddings[seg.sentences.clone()];
                cohesion(slice) < MIN_COHESION
            })
            .count();
        outcomes.push(ChunkOutcome {
            tier,
            segments,
            index_ball: None,
            skipped: None,
            low_cohesion_segments,
        });
    }

    // ---- 阶段 4：overlap 重嵌（同样批量）----

    if cfg.overlap_chars > 0 {
        let mut inputs: Vec<String> = Vec::new();
        let mut owners: Vec<usize> = Vec::new();
        for (i, o) in outcomes.iter().enumerate() {
            for seg in &o.segments {
                inputs.push(seg.embed_input().to_string());
                owners.push(i);
            }
        }
        if !inputs.is_empty() {
            let embs = backend
                .embed_batch(&inputs)
                .await?;
            if embs.len() != inputs.len() {
                return Err(ChunkError::Invariant(format!(
                    "overlap 段嵌入数量 {} ≠ 段数 {}",
                    embs.len(),
                    inputs.len()
                )));
            }
            let mut cursor = 0usize;
            for (i, o) in outcomes.iter_mut().enumerate() {
                for seg in o.segments.iter_mut() {
                    debug_assert_eq!(owners[cursor], i);
                    seg.embedding = embs[cursor].clone();
                    cursor += 1;
                }
            }
        }
    }

    Ok(outcomes)
}

/// 冷存储回源键。稳定哈希（同一文本同一键），不依赖随机种子。
fn cold_key(source: &str, text: &str) -> String {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    text.len().hash(&mut hasher);
    // 只哈希前 4KB：超长文本全量哈希成本高，且碰撞概率已足够低。
    for byte in text
        .as_bytes()
        .iter()
        .take(4096)
    {
        byte.hash(&mut hasher);
    }
    format!("cold://{source}/{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_key_is_stable_and_distinct() {
        let a = cold_key("read_file", "内容A");
        let b = cold_key("read_file", "内容A");
        let c = cold_key("read_file", "内容B");
        let d = cold_key("other", "内容A");
        assert_eq!(a, b, "同一输入必须得到同一键");
        assert_ne!(a, c, "不同文本应得到不同键");
        assert_ne!(a, d, "不同来源应得到不同键");
        assert!(a.starts_with("cold://read_file/"));
    }

    #[test]
    fn fragment_skipped_without_embedding() {
        // 用一个会 panic 的后端：碎片档 不应该调用嵌入
        struct PanicBackend;
        #[async_trait::async_trait]
        impl EmbeddingBackend for PanicBackend {
            async fn embed(&self, _: &str) -> Result<Vec<f32>, dayu_domain::error::EmbeddingError> {
                panic!("碎片档 不应调用嵌入");
            }
            async fn embed_batch(&self, _: &[String]) -> Result<Vec<Vec<f32>>, dayu_domain::error::EmbeddingError> {
                panic!("碎片档 不应调用嵌入");
            }
            fn dimension(&self) -> usize {
                4
            }
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let out = rt
            .block_on(chunk_text("好", &PanicBackend, &ChunkConfig::default(), &TierConfig::default(), "user"))
            .expect("碎片档 不应报错");

        assert_eq!(out.tier, Tier::Fragment);
        assert_eq!(out.skipped, Some(Skipped::Fragment));
        assert!(!out.has_output());
    }

    #[test]
    fn filler_text_is_skipped_by_density() {
        // 造一段 30 字但全是虚词的文本
        let filler = "好的，我先看一下，然后再跟你说一下，好的好的。";
        assert!(filler.chars().count() > 20, "需要超过 碎片档 阈值");
        let d = information_density(filler);
        assert!(d < MIN_INFORMATION_DENSITY, "过渡语密度 {d} 应低于阈值");
    }
}
