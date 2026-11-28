//! 切分配置。

use std::sync::Arc;

use crate::error::ChunkError;

/// token 计数函数：给定文本返回 token 数。
///
/// 生产路径必须注入真实 tokenizer（[`crate::tokenizer::TokenCounter`]）。
/// 默认实现退回字符数，只用于单测和不关心 token 的场景——中文 1 字 ≈ 1.5 token，
/// 用字符数会把 350 字符算成 350 token，实际 500+，直接顶到上限外。
pub type LengthFn = Arc<dyn Fn(&str) -> usize + Send + Sync>;

/// 段内聚度底线。低于此值的段视为「混了多件事」。
///
/// 0.6 与大禹 `split_sweep`（条目 3.17）的触发阈值一致：写入侧切到 0.6 以上，
/// `split_sweep` 就永远不需要因为内聚度不足而分裂。
pub const MIN_COHESION: f32 = 0.6;

/// 默认长度函数：字符数。**生产不要用**，见 [`LengthFn`]。
pub fn char_length(text: &str) -> usize {
    text.chars().count()
}

/// 切分配置。
///
/// 两个长度上限同时生效，任一超出即切：
/// - `max_chars`：中文字符数上限（写死 300）
/// - `max_tokens`：token 数上限（需要真实 tokenizer）
///
/// 没有字符数下限：短段不会被强制合并，只有语义相近才合。
#[derive(Clone)]
pub struct ChunkConfig {
    /// 单段字符数上限。
    pub max_chars: usize,

    /// 单段 token 数上限。与 `max_chars` 同时生效，任一超出即切。
    pub max_tokens: usize,

    /// 相邻句余弦低于此值，判为语义边界。
    ///
    /// **默认 0.5**。设 0.0 可关闭语义边界，退化为纯长度装填。
    ///
    /// 实测（2026-11-14，bge-m3，4 类语料，`test/out/chunk-compare.md`）：
    ///
    /// | 语料 | 关边界（纯装填） | 开边界（0.5） |
    /// |:--|:--|:--|
    /// | 对话 | 4 段 / 段内聚度 50% / 段间区分度 33% | **7 段 / 段内聚度 86% / 段间区分度 100%** |
    /// | 文档 | 5 段 / 段内聚度 80% / 段间区分度 25% | **7 段 / 段内聚度 86% / 段间区分度 67%** |
    /// | 代码 | 14 段 / 段内聚度 79% / 段间区分度 100% | **17 段 / 段内聚度 88% / 段间区分度 88%** |
    ///
    /// 开边界后段更短（152 vs 267 字符），这是「多切」的必然代价；
    /// 但 段内聚度（段内聚）和 段间区分度（段间差异）都显著更好，说明切点更准。
    pub theta_break: f32,

    /// 相邻段余弦高于此值，合回一段。
    ///
    /// **已不参与切分决策**（架构改为「稀疏边界 + 长度装填」后不再有合并阶段）。
    /// 保留字段是为了配置兼容与将来可能的「跨区间合并」实验。
    pub theta_merge: f32,

    /// 单句最小字符数。低于此值的句子并入相邻句，避免一句话一个球。
    pub min_sentence_chars: usize,

    /// 句子终止符。
    pub delimiters: Vec<char>,

    /// 是否按文体自动调整 `theta_break`。
    ///
    /// 为 `true` 时，`pipeline::chunk_text` 会用 [`crate::script::detect_script`]
    /// 判定文体，再用 [`crate::script::ScriptKind::recommended_theta_break`]
    /// 覆盖 `theta_break`。文言（0.35）、代码（0.6）、日志（0.8）各有一套值。
    ///
    /// 需要固定阈值时设为 `false`。
    pub auto_theta_break: bool,

    /// 段间重叠字符数。`0` 表示不重叠。
    ///
    /// 重叠只进 [`crate::merge::Segment::embed_text`]，不进 `text`：
    /// 段本身仍受 `max_chars` 约束（存内容列表、渲染注入都用 `text`），
    /// 只有算嵌入时把上一段尾部带上，缓解「段首缺上下文」的嵌入偏移。
    ///
    /// 必须小于 `max_chars`，否则上段尾就装不下了。
    pub overlap_chars: usize,

    /// token 计数函数。
    pub token_fn: LengthFn,
}

impl std::fmt::Debug for ChunkConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkConfig")
            .field("max_chars", &self.max_chars)
            .field("max_tokens", &self.max_tokens)
            .field("theta_break", &self.theta_break)
            .field("theta_merge", &self.theta_merge)
            .field("min_sentence_chars", &self.min_sentence_chars)
            .finish_non_exhaustive()
    }
}

impl Default for ChunkConfig {
    fn default() -> Self {
        Self {
            // 170 字符 ≈ 256 token（中文 1 字 ≈ 1.5 token）。
            // 15 个语料 × 3 档实测：256 档段间区分度 95.0%，高于 384 的 93.7%
            // 和 512 的 90.7%（docs/33 12.10）。
            max_chars: 170,
            // 256 是实测最优档，不是模型上限。512 在日志语料上段间区分度
            // 掉到 44.5%（docs/33 12.4 假设 5）。
            max_tokens: 256,
            theta_break: 0.5,
            theta_merge: 0.85,
            min_sentence_chars: 20,
            // 中文句末 + 换行。英文句点由 `sentence` 模块单独处理（需判断后跟空白）。
            delimiters: vec!['。', '！', '？', '；', '\n'],
            auto_theta_break: true,
            // 默认不重叠：overlap 会让嵌入文本变长，增加嵌入耗时；
            // 需要缓解「段首缺上下文」时再开（建议 32–64）。
            overlap_chars: 0,
            token_fn: Arc::new(char_length),
        }
    }
}

impl ChunkConfig {
    /// 注入真实 tokenizer。这是生产路径唯一正确的构造方式。
    pub fn with_tokenizer(mut self, counter: crate::tokenizer::TokenCounter) -> Self {
        self.token_fn = counter.into_length_fn();
        self
    }

    /// 计 token 数。
    pub fn count_tokens(&self, text: &str) -> usize {
        (self.token_fn)(text)
    }

    /// 段是否超限（字符或 token 任一超出）。
    pub fn is_oversized(&self, text: &str) -> bool {
        text.chars().count() > self.max_chars || self.count_tokens(text) > self.max_tokens
    }

    /// 两段合并后是否仍在上限内。
    pub fn can_combine(&self, a: &str, b: &str) -> bool {
        let chars = a.chars().count() + b.chars().count() + 1; // +1 是连接用的空格
        if chars > self.max_chars {
            return false;
        }
        self.count_tokens(&format!("{a} {b}")) <= self.max_tokens
    }

    /// 前置校验。非法配置在切分开始前就失败，不进入算法。
    pub fn validate(&self) -> Result<(), ChunkError> {
        if self.max_chars == 0 {
            return Err(ChunkError::Config("max_chars 不能为 0".into()));
        }
        if self.max_tokens == 0 {
            return Err(ChunkError::Config("max_tokens 不能为 0".into()));
        }
        if !(0.0..1.0).contains(&self.theta_break) {
            return Err(ChunkError::Config(format!(
                "theta_break 必须在 [0, 1) 内，实际 {}（0 表示关闭语义边界）",
                self.theta_break
            )));
        }
        if !(0.0..=1.0).contains(&self.theta_merge) {
            return Err(ChunkError::Config(format!("theta_merge 必须在 (0, 1] 内，实际 {}", self.theta_merge)));
        }
        // 合并阈值低于切分阈值 = 切完立刻合回，切分毫无意义。
        // theta_break == 0（关闭）时不适用。
        if self.theta_break > 0.0 && self.theta_merge <= self.theta_break {
            return Err(ChunkError::Config(format!(
                "theta_merge({}) 必须大于 theta_break({})，否则切完立刻合回",
                self.theta_merge, self.theta_break
            )));
        }
        if self.delimiters.is_empty() {
            return Err(ChunkError::Config("delimiters 不能为空".into()));
        }
        if self.overlap_chars >= self.max_chars {
            return Err(ChunkError::Config(format!(
                "overlap_chars({}) 必须小于 max_chars({})，否则上段尾就超限了",
                self.overlap_chars, self.max_chars
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        ChunkConfig::default()
            .validate()
            .expect("默认配置应合法");
    }

    #[test]
    fn merge_threshold_must_exceed_break() {
        let cfg = ChunkConfig {
            theta_break: 0.9,
            theta_merge: 0.8,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn oversized_detects_char_limit() {
        // 不硬编码 300：默认值会随实测调整（当前 170），用 cfg.max_chars 推导。
        let cfg = ChunkConfig::default();
        assert!(!cfg.is_oversized("短文本"));
        assert!(cfg.is_oversized(&"字".repeat(cfg.max_chars + 1)));
    }

    #[test]
    fn can_combine_respects_char_limit() {
        let cfg = ChunkConfig::default();
        let half = cfg.max_chars / 2 - 1;
        assert!(cfg.can_combine(&"字".repeat(half), &"字".repeat(half)));
        let over = cfg.max_chars;
        assert!(!cfg.can_combine(&"字".repeat(over), &"字".repeat(over)));
    }
}
