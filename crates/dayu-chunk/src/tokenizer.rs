//! 真实 token 计数。
//!
//! 为什么不能用字符数：中文 1 字 ≈ 1.5 token。350 个中文字符实际是 500+ token，
//! 正好顶到 512 上限外，会被嵌入模型截断。
//!
//! 用模型自己的 `tokenizer.json`，而不是 `tiktoken-rs`（那是 OpenAI 的
//! `o200k_base`，对 Qwen 不准）。

use std::path::Path;
use std::sync::Arc;

use tokenizers::Tokenizer;

use crate::error::ChunkError;

/// 线程安全的 token 计数器。
///
/// `Tokenizer::encode` 需要 `&self`，`tokenizers` 内部已经保证线程安全，
/// 这里用 `Arc` 是为了在 `ChunkConfig` 里低成本克隆。
#[derive(Clone)]
pub struct TokenCounter {
    tokenizer: Arc<Tokenizer>,
}

impl std::fmt::Debug for TokenCounter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenCounter")
            .finish_non_exhaustive()
    }
}

impl TokenCounter {
    /// 从 `tokenizer.json` 加载。
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ChunkError> {
        let path = path.as_ref();
        let tokenizer = Tokenizer::from_file(path)
            .map_err(|e| ChunkError::Tokenizer(format!("加载 {} 失败：{e}", path.display())))?;
        // tokenizer.json 可能自带 padding 配置（例如固定补到 512），
        // 那会让 `get_ids().len()` 永远是 512，计数完全失效。
        let mut tokenizer = tokenizer;
        tokenizer.with_padding(None);
        Ok(Self {
            tokenizer: Arc::new(tokenizer),
        })
    }

    /// 计 token 数（不含特殊 token，不含 padding）。
    ///
    /// 编码失败时退回字符数——宁可多算，不可让「计数失败」变成「不设上限」。
    pub fn count(&self, text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        match self
            .tokenizer
            .encode(text, false)
        {
            Ok(encoding) => encoding.get_ids().len(),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    chars = text.chars().count(),
                    "token 编码失败，退回字符数"
                );
                text.chars().count()
            }
        }
    }

    /// 包成 [`crate::config::LengthFn`]，供 `ChunkConfig` 注入。
    pub fn into_length_fn(self) -> crate::config::LengthFn {
        Arc::new(move |text: &str| self.count(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用 tokenizer：生产嵌入模型（LM Studio 的
    /// `text-embedding-qwen3-embedding-0.6b`）的尺子。
    /// 可用 `DAYU_TOKENIZER_JSON` 覆盖。
    fn tokenizer_path() -> String {
        std::env::var("DAYU_TOKENIZER_JSON")
            .unwrap_or_else(|_| "E:/dev_data/huggingface_models/Qwen/Qwen3-Embedding-0.6B/tokenizer.json".to_string())
    }

    #[test]
    fn chinese_token_ratio_is_measured() {
        let Ok(counter) = TokenCounter::from_file(tokenizer_path()) else {
            eprintln!("跳过：tokenizer.json 不存在");
            return;
        };

        let text = "这是一段用于验证中文 token 计数比字符数多的测试文本。";
        let chars = text.chars().count();
        let tokens = counter.count(text);

        // 不断言方向：实测 pizza-embed-zh-small 的中文 token 数**少于**字符数
        // （词表里中文双字词被 BPE 合并）。这里只记录真实比例，供 `max_tokens`
        // 与 `max_chars` 的关系校准参考。
        eprintln!("中文 token/字符 = {tokens}/{chars} = {:.3}", tokens as f32 / chars as f32);
        assert!(tokens > 0, "token 计数不应为 0");
    }

    #[test]
    fn empty_text_is_zero_tokens() {
        let Ok(counter) = TokenCounter::from_file(tokenizer_path()) else {
            return;
        };
        assert_eq!(counter.count(""), 0);
    }
}
