//! 词面召回通道（BM25）
//!
//! 第二条检索通道：**纯统计，不需要模型**。靠词频和文档频率打分，
//! 与余弦/多向量在语义空间里「看不见」的精确串形成互补。
//!
//! # 为什么需要它
//!
//! 嵌入模型对「专有名词、型号、编号、错误码」这类**低频精确串**天然不敏感：
//! `HTTP 502` 和 `HTTP 503` 在语义空间里几乎重合，`SHA-256` 和 `SHA-512`
//! 也是。BM25 靠精确词匹配把这类查询救回来（`docs/16` §3.1 场景 5/12）。
//!
//! # 分词策略
//!
//! 不引入分词器，用「字符 n-gram」：
//!
//! | 输入 | token |
//! |:--|:--|
//! | 连续 ASCII 字母/数字 | 整段小写（`http502`） |
//! | 汉字 | unigram + bigram（`记`、`忆`、`记忆`） |
//! | 其他（标点、空白） | 丢弃 |
//!
//! 为什么 bigram 而不是单字：单字在中文里歧义太大（「的」「了」高频无信息），
//! bigram 已经能表达大部分词，且不需要词典。代价是索引比词级大 2–3 倍，
//! 但球的内容本来就短（`max_chars` 170），可接受。
//!
//! # 归一化
//!
//! BM25 原始分无上界，而 `combined(cos, maxsim, beta)` 假设第二项 ∈ [0,1]。
//! 用 `1 - exp(-score / scale)` 压到 `[0, 1)`：单调递增、无需查本次最大值、
//! 不会因为「本次查询只有一个球命中」就把 1 分发给它。

use dayu_domain::types::BallId;
use std::collections::HashMap;

/// BM25 索引
///
/// 内存态，进程启动后从存储重建。不做持久化：
/// 索引可以从球的 `content_list` 完全重建，存两份反而要处理一致性。
#[derive(Debug, Default)]
pub struct Bm25Index {
    /// 词 → (球 → 词频)
    postings: HashMap<String, HashMap<BallId, u32>>,
    /// 球 → 文档长度（token 数）
    doc_len: HashMap<BallId, u32>,
    /// 总 token 数（算 avgdl 用）
    total_len: u64,
}

impl Bm25Index {
    /// 新建空索引
    pub fn new() -> Self {
        Self::default()
    }

    /// 球数量
    pub fn len(&self) -> usize {
        self.doc_len.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.doc_len.is_empty()
    }

    /// 清空索引（重建时用）
    pub fn clear(&mut self) {
        self.postings.clear();
        self.doc_len.clear();
        self.total_len = 0;
    }

    /// 索引一个球（已存在则先移除）
    pub fn index(&mut self, ball_id: BallId, text: &str) {
        self.remove(ball_id);
        let tokens = tokenize(text);
        if tokens.is_empty() {
            return;
        }
        self.doc_len.insert(ball_id, tokens.len() as u32);
        self.total_len += tokens.len() as u64;
        for t in tokens {
            self.postings
                .entry(t)
                .or_default()
                .entry(ball_id)
                .and_modify(|c| *c += 1)
                .or_insert(1);
        }
    }

    /// 移除一个球
    pub fn remove(&mut self, ball_id: BallId) {
        let Some(len) = self.doc_len.remove(&ball_id) else {
            return;
        };
        self.total_len = self.total_len.saturating_sub(u64::from(len));
        // 只清掉包含该球的倒排项；保留空 map 会让 postings 无限膨胀
        self.postings.retain(|_, docs| {
            docs.remove(&ball_id);
            !docs.is_empty()
        });
    }

    /// 检索，返回 `(球, 归一化分 ∈ [0,1))`，按分降序
    ///
    /// `k1` / `b` 见 [`Bm25Params`]。
    pub fn search(&self, query: &str, top_k: usize, params: Bm25Params) -> Vec<(BallId, f64)> {
        if self.is_empty() || top_k == 0 {
            return Vec::new();
        }
        let n = self.doc_len.len() as f64;
        let avgdl = if self.doc_len.is_empty() {
            0.0
        } else {
            self.total_len as f64 / n
        };
        if avgdl <= 0.0 {
            return Vec::new();
        }

        let mut scores: HashMap<BallId, f64> = HashMap::new();
        for t in tokenize(query) {
            let Some(docs) = self.postings.get(&t) else {
                continue;
            };
            let df = docs.len() as f64;
            // Lucene 变体：`+1` 保证 idf 恒正（经典公式在 df > N/2 时为负）
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();

            for (&ball_id, &tf) in docs {
                let dl = f64::from(*self.doc_len.get(&ball_id).unwrap_or(&1));
                let tf = f64::from(tf);
                let denom = tf + params.k1 * (1.0 - params.b + params.b * dl / avgdl);
                if denom > 0.0 {
                    *scores
                        .entry(ball_id)
                        .or_insert(0.0) += idf * tf * (params.k1 + 1.0) / denom;
                }
            }
        }

        let mut out: Vec<(BallId, f64)> = scores
            .into_iter()
            .map(|(id, s)| (id, normalize_bm25(s)))
            .collect();
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        out.truncate(top_k);
        out
    }
}

/// BM25 参数
#[derive(Debug, Clone, Copy)]
pub struct Bm25Params {
    /// 词频饱和参数
    pub k1: f64,
    /// 长度归一化参数
    pub b: f64,
}

impl Default for Bm25Params {
    fn default() -> Self {
        Self { k1: 1.2, b: 0.75 }
    }
}

/// 归一化尺度：`score / scale` 作为 `exp` 的指数
///
/// 取 8.0 的依据：典型 BM25 命中分在 2–15 之间（一个强匹配词的
/// `idf × (k1+1)` 约 3–6）。除以 8 后 `1 - exp(-x)` 在 0.22–0.85，
/// 既不饱和也不埋没。
const NORMALIZE_SCALE: f64 = 8.0;

/// `[0, +∞)` → `[0, 1)`
fn normalize_bm25(score: f64) -> f64 {
    if score <= 0.0 {
        return 0.0;
    }
    1.0 - (-score / NORMALIZE_SCALE).exp()
}

/// 分词：ASCII 词整体、汉字 unigram + bigram
///
/// # 数字内的小数点不拆
///
/// `TLS 1.3` 和 `TLS 1.2` 的区别就在小数点后的数字。若把 `1.3` 拆成
/// `1` 和 `3`，两条球共享 `1`，BM25 就分不开——这正是词面召回该救的
/// 场景，却因为分词而被破坏。
///
/// 只保留「数字`.`数字」的点；`file.txt` 这类仍是 `file` + `txt`。
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ascii = String::new();
    let mut prev_han: Option<char> = None;
    let mut chars = text.chars().peekable();

    let flush = |ascii: &mut String, out: &mut Vec<String>| {
        if !ascii.is_empty() {
            out.push(std::mem::take(ascii));
        }
    };

    while let Some(ch) = chars.next() {
        if ch.is_ascii_alphanumeric() {
            ascii.push(ch.to_ascii_lowercase());
            prev_han = None;
            continue;
        }

        // 数字之间的小数点：`1.3` 保持为一个 token
        if ch == '.'
            && ascii.chars().last().is_some_and(|c| c.is_ascii_digit())
            && chars.peek().is_some_and(|c| c.is_ascii_digit())
        {
            ascii.push('.');
            prev_han = None;
            continue;
        }

        flush(&mut ascii, &mut out);

        if is_han(ch) {
            out.push(ch.to_string());
            if let Some(p) = prev_han {
                let mut bg = String::with_capacity(6);
                bg.push(p);
                bg.push(ch);
                out.push(bg);
            }
            prev_han = Some(ch);
        } else {
            prev_han = None;
        }
    }
    flush(&mut ascii, &mut out);
    out
}

/// 是否汉字（CJK 统一表意文字基本区 + 扩展 A）
fn is_han(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bid(n: u64) -> BallId {
        BallId(n)
    }

    #[test]
    fn tokenize_splits_ascii_and_han() {
        let t = tokenize("HTTP 502 错误码");
        assert!(t.contains(&"http".to_string()));
        assert!(t.contains(&"502".to_string()));
        assert!(t.contains(&"错".to_string()));
        assert!(t.contains(&"错误".to_string()));
        assert!(t.contains(&"误码".to_string()));
    }

    #[test]
    fn tokenize_lowercases_ascii() {
        let t = tokenize("SHA-256");
        assert!(t.contains(&"sha".to_string()));
        assert!(t.contains(&"256".to_string()));
    }

    #[test]
    fn tokenize_keeps_decimal_point() {
        let t = tokenize("TLS 1.3");
        assert!(t.contains(&"tls".to_string()));
        assert!(t.contains(&"1.3".to_string()), "1.3 应保持为单个 token，实际 {t:?}");
        assert!(!t.contains(&"3".to_string()), "不应拆出裸 3");
    }

    #[test]
    fn tokenize_does_not_join_filename_dot() {
        let t = tokenize("file.txt");
        assert_eq!(t, vec!["file".to_string(), "txt".to_string()]);
    }

    #[test]
    fn tokenize_does_not_keep_trailing_dot() {
        let t = tokenize("version 1.");
        assert!(t.contains(&"1".to_string()));
        assert!(!t.iter().any(|x| x.ends_with('.')));
    }

    #[test]
    fn tokenize_drops_punctuation() {
        let t = tokenize("，。！？、；：");
        assert!(t.is_empty());
    }

    #[test]
    fn index_and_search_finds_exact_term() {
        let mut idx = Bm25Index::new();
        idx.index(bid(1), "HTTP 502 是网关错误");
        idx.index(bid(2), "记忆系统的语义召回");
        idx.index(bid(3), "向量检索提升准确率");

        let hits = idx.search("HTTP 502", 3, Bm25Params::default());
        assert_eq!(hits[0].0, bid(1));
    }

    #[test]
    fn search_returns_normalized_scores() {
        let mut idx = Bm25Index::new();
        idx.index(bid(1), "记忆系统");
        idx.index(bid(2), "记忆");
        let hits = idx.search("记忆", 10, Bm25Params::default());
        assert!(!hits.is_empty());
        for (_, s) in &hits {
            assert!((0.0..1.0).contains(s), "score {s} out of [0,1)");
        }
    }

    #[test]
    fn remove_clears_doc_and_postings() {
        let mut idx = Bm25Index::new();
        idx.index(bid(1), "记忆系统");
        assert_eq!(idx.len(), 1);
        idx.remove(bid(1));
        assert!(idx.is_empty());
        assert!(idx.postings.is_empty(), "空倒排项应被清理");
    }

    /// 重建索引应替换旧词
    ///
    /// 用「记忆 / 向量」而不是「旧的 / 新的」：后者共享虚词「的」，
    /// bigram 分词下必然互相命中，测不出「替换」这件事。
    #[test]
    fn reindex_replaces_old_terms() {
        let mut idx = Bm25Index::new();
        idx.index(bid(1), "记忆系统");
        idx.index(bid(1), "向量检索");
        assert_eq!(idx.len(), 1);
        let old = idx.search("记忆", 10, Bm25Params::default());
        assert!(old.is_empty(), "旧词应已移除");
        let new = idx.search("向量", 10, Bm25Params::default());
        assert_eq!(new[0].0, bid(1));
    }

    #[test]
    fn empty_query_returns_nothing() {
        let mut idx = Bm25Index::new();
        idx.index(bid(1), "记忆系统");
        assert!(idx.search("", 10, Bm25Params::default()).is_empty());
        assert!(idx.search("，。", 10, Bm25Params::default()).is_empty());
    }

    #[test]
    fn top_k_truncates() {
        let mut idx = Bm25Index::new();
        for i in 0..10 {
            idx.index(bid(i), "记忆系统");
        }
        assert_eq!(idx.search("记忆", 3, Bm25Params::default()).len(), 3);
    }

    #[test]
    fn rare_term_scores_higher_than_common() {
        let mut idx = Bm25Index::new();
        // 「记忆」出现在所有文档，「sha256」只在一个
        for i in 0..5 {
            idx.index(bid(i), "记忆系统");
        }
        idx.index(bid(5), "记忆 SHA256 校验");
        let hits = idx.search("记忆 sha256", 10, Bm25Params::default());
        assert_eq!(hits[0].0, bid(5), "含稀有词的文档应排第一");
    }
}
