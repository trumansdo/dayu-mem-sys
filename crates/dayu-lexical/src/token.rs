//! 分词：jieba 切汉字，自有逻辑切 ASCII
//!
//! # 为什么汉字交给 jieba
//!
//! 早期版本用「汉字 unigram + bigram」暴力切：`起始球` → `起`、`始`、`球`、
//! `起始`、`始球`。两个后果：
//!
//! 1. **索引膨胀一倍**：n 个汉字产出 2n−1 个 token
//! 2. **失去区分度**：`球` 和 `起始球` 共享 `球` 这个 token，IDF 算不出
//!    两者的差别，搜「起始球」会把所有提到「球」的内容都拉上来
//!
//! jieba 的 `cut_for_search` 正是为倒排索引设计的：精确模式切完，再把
//! 长词补出子词（`中华人民共和国` → `中华`、`人民`、`共和`、`共和国`、
//! `中华人民共和国`），既保召回又不膨胀。
//!
//! # 为什么 ASCII 不交给 jieba
//!
//! jieba 对英文只做「连续字母数字整体保留」，不认小数点。`TLS 1.3` 会被
//! 切成 `TLS`、`1`、`3`——而 `1.3` 和 `1.2` 的区别恰恰在这个点上，拆开
//! 之后两条球共享 `1`，BM25 分不开，词面召回该救的场景反而被破坏。
//!
//! 所以文本先按「汉字段 / 非汉字段」切开，汉字段交 jieba，非汉字段走
//! 本模块自己的 ASCII 规则。
//!
//! # 词典与索引的一致性
//!
//! 倒排索引存的是 token。**词典一变，同一条文本切出的 token 就变了**——
//! 旧索引里存的是旧切法的 token，新查询用新切法，两边对不上，检索静默
//! 失效。所以 [`dict_version`] 会写进索引元数据，打开时比对，不一致就
//! 必须重建。
//!
//! 版本用「术语表内容 + jieba 版本」的哈希，不是手写数字——手写的版本号
//! 迟早会忘记递增。

use std::sync::OnceLock;

use jieba_rs::Jieba;

/// 大禹术语表，编译进二进制
const USER_DICT: &str = include_str!("../dict/dayu_terms.txt");

/// 全局分词器
///
/// `Jieba::new()` 要加载约 35 万词的内置词典，耗时约 200 ms、常驻约 40 MB。
/// 每个 profile 一个 `LexicalStore`，若各自持有一份，100 个 profile 就是
/// 20 秒启动、4 GB 内存。所以进程内共享一份，只读、无需加锁。
fn jieba() -> &'static Jieba {
    static INSTANCE: OnceLock<Jieba> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let mut j = Jieba::new();
        // 加载失败只可能是词典格式错，那是编译期就该发现的错误；
        // 运行时若真出错，降级为「只用内置词典」比 panic 更合适——
        // 检索质量下降，但服务还能用。
        if let Err(e) = j.load_dict(&mut std::io::Cursor::new(USER_DICT)) {
            tracing::warn!(error = %e, "大禹术语表加载失败，降级为 jieba 内置词典");
        }
        j
    })
}

/// 词典版本：`jieba` 版本 + 术语表内容的 FNV-1a 64 位哈希
///
/// 写进索引元数据。打开库时比对，不一致说明「库里存的 token 是旧切法的」，
/// 必须重建，否则检索会静默失效。
pub fn dict_version() -> String {
    format!("{}+{:016x}", JIEBA_VERSION, fnv1a64(USER_DICT.as_bytes()))
}

/// 分词：汉字段走 jieba，非汉字段走 ASCII 规则
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut han = String::new();
    let mut ascii = String::new();
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        if is_han(ch) {
            flush_ascii(&mut ascii, &mut out);
            han.push(ch);
            continue;
        }

        // 数字之间的小数点：`1.3` 保持为一个 token
        if ch == '.'
            && ascii.chars().last().is_some_and(|c| c.is_ascii_digit())
            && chars.peek().is_some_and(|c| c.is_ascii_digit())
        {
            flush_han(&mut han, &mut out);
            ascii.push('.');
            continue;
        }

        if ch.is_ascii_alphanumeric() {
            flush_han(&mut han, &mut out);
            ascii.push(ch.to_ascii_lowercase());
            continue;
        }

        flush_han(&mut han, &mut out);
        flush_ascii(&mut ascii, &mut out);
    }
    flush_han(&mut han, &mut out);
    flush_ascii(&mut ascii, &mut out);
    out
}

fn flush_ascii(ascii: &mut String, out: &mut Vec<String>) {
    if !ascii.is_empty() {
        out.push(std::mem::take(ascii));
    }
}

/// 汉字段交给 jieba
///
/// `cut_for_search(_, true)`：`true` 是 HMM，开启未登录词识别。大禹的球
/// 里全是自造词（`水球`、`起始球`），术语表只能覆盖一部分，剩下靠 HMM
/// 兜底——比关闭时多识别一些新词，代价是偶发切错，但切错只是少一个
/// token，不影响正确性。
fn flush_han(han: &mut String, out: &mut Vec<String>) {
    if han.is_empty() {
        return;
    }
    let segment = std::mem::take(han);
    for token in jieba().cut_for_search(&segment, true) {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
}

/// 是否汉字（CJK 统一表意文字基本区 + 扩展 A）
fn is_han(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

/// jieba-rs 的版本，参与 [`dict_version`]
///
/// 硬编码而不是 `env!("CARGO_PKG_VERSION")`——后者是 `dayu-lexical` 的版本，
/// 跟分词结果无关。jieba 升级可能改变内置词典或切分规则，必须让索引失效。
const JIEBA_VERSION: &str = "jieba-rs-0.7";

fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(PRIME);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_ascii_and_han() {
        let t = tokenize("HTTP 502 错误码");
        assert!(t.contains(&"http".to_string()));
        assert!(t.contains(&"502".to_string()));
        assert!(t.contains(&"错误".to_string()), "jieba 应切出「错误」，实际 {t:?}");
    }

    #[test]
    fn lowercases_ascii() {
        let t = tokenize("SHA-256");
        assert!(t.contains(&"sha".to_string()));
        assert!(t.contains(&"256".to_string()));
    }

    #[test]
    fn keeps_decimal_point() {
        let t = tokenize("TLS 1.3");
        assert!(t.contains(&"tls".to_string()));
        assert!(t.contains(&"1.3".to_string()), "1.3 应保持为单个 token，实际 {t:?}");
        assert!(!t.contains(&"3".to_string()), "不应拆出裸 3");
    }

    #[test]
    fn does_not_join_filename_dot() {
        assert_eq!(tokenize("file.txt"), vec!["file".to_string(), "txt".to_string()]);
    }

    #[test]
    fn does_not_keep_trailing_dot() {
        let t = tokenize("version 1.");
        assert!(t.contains(&"1".to_string()));
        assert!(!t.iter().any(|x| x.ends_with('.')));
    }

    #[test]
    fn empty_input_yields_no_tokens() {
        assert!(tokenize("").is_empty());
        assert!(tokenize("   \n\t ").is_empty());
    }

    #[test]
    fn user_dict_makes_domain_terms_single_tokens() {
        // 术语表里有的词必须整词成 token，否则「球」和「起始球」无法区分。
        let t = tokenize("起始球余弦超过阈值");
        assert!(t.contains(&"起始球".to_string()), "实际 {t:?}");
        assert!(t.contains(&"余弦".to_string()), "实际 {t:?}");
        assert!(t.contains(&"阈值".to_string()), "实际 {t:?}");
    }

    #[test]
    fn tcm_terms_survive_tokenization() {
        let t = tokenize("太阳病头痛发热，桂枝汤主之");
        assert!(t.contains(&"太阳病".to_string()), "实际 {t:?}");
        assert!(t.contains(&"桂枝汤".to_string()), "实际 {t:?}");
    }

    #[test]
    fn cut_for_search_adds_subwords_for_long_terms() {
        // `cut_for_search` 的语义：长词补出子词。`离线巩固` 在术语表里，
        // 应当同时产出整词和子词，保证搜「巩固」也能命中。
        let t = tokenize("离线巩固");
        assert!(t.contains(&"离线巩固".to_string()), "实际 {t:?}");
        assert!(t.contains(&"巩固".to_string()), "子词应保留，实际 {t:?}");
    }

    #[test]
    fn dict_version_is_stable() {
        assert_eq!(dict_version(), dict_version());
        assert!(dict_version().starts_with("jieba-rs-0.7+"));
    }
}
