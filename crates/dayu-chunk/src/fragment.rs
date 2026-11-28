//! 碎片判定：什么文本不值得成为一条记忆。
//!
//! # 为什么不能只看长度
//!
//! 早期用「≤ 20 字符」判碎片（`TierConfig::fragment_max_chars`）。这条规则
//! 两头都错：
//!
//! | 文本 | 长度 | 该不该建球 | 纯长度判据 |
//! |:--|--:|:--|:--|
//! | 「什么是 MVCC」 | 8 | **该**（有实体、有命题） | 误判为碎片 |
//! | 「好的，我明白了，那就按你说的办吧」 | 16 | 不该（纯应答） | 误判为正常 |
//!
//! 长度是**相关性极弱**的代理指标。真正决定一条文本值不值得记的是
//! **它有没有承载一个可陈述的命题**。
//!
//! # 四层判据，逐层收紧
//!
//! 任一层命中即碎片，但每层都刻意做窄——宁可漏判（把碎片当记忆存进去，
//! 后续靠衰减淘汰），也不误判（把有内容的短句丢掉，那是永久损失）。
//!
//! | 层 | 判据 | 拦什么 | 放过什么 |
//! |:--|:--|:--|:--|
//! | ① | 去空白后 ≤ 2 字符 | 「好」「嗯」「1」 | 「为啥」「502」 |
//! | ② | 整条命中应答白名单 | 「收到」「明白了」「ok」 | 「好是好，但是…」 |
//! | ③ | 整条是裸引用 | 「第2条」「上面那个」 | 「第2条说的什么」 |
//! | ④ | 去停用字后 ≤ 1 字符 | 「好的呀」「是的呢」 | 「什么是 MVCC」 |

use crate::tier::information_density;
use dayu_domain::types::FragmentConfig;

/// 内置的纯应答词表（`FragmentConfig::ack_words` 为 `None` 时使用）。
///
/// 只收「纯应答」——表示收到/同意/致谢，不承载任何命题。
/// **刻意不收**「对」「是」「行」：它们在技术讨论里常是有效确认
/// （「对，就是这个原因」的省略形式），且 1 字符已被第 ① 层拦住。
///
/// 词表大时可配 `FragmentConfig::lexicon_path` 指向单独的 TOML 文件。
pub const DEFAULT_ACK_WORDS: &[&str] = &[
    // 中文
    "好", "好的", "好滴", "好嘞", "嗯", "嗯嗯", "恩", "收到", "了解", "明白",
    "明白了", "知道了", "懂了", "可以", "行吧", "没问题", "谢谢", "多谢", "感谢",
    "继续", "接着来", "是的", "没错", "不是", "不行", "不可以",
    // 英文（归一化后无空格）
    "ok", "okay", "k", "yes", "no", "yep", "nope", "yeah", "sure", "thanks",
    "thx", "gotit", "gotcha", "fine", "cool", "nice",
];

/// 内置的裸引用词表（`FragmentConfig::bare_references` 为 `None` 时使用）。
///
/// 注意这些词在**带内容**时不该被判碎片：
/// - 「第2条」→ 碎片
/// - 「第2条说的什么」→ 不是（末尾有疑问）
/// - 「上面那个」→ 碎片
/// - 「上面那个方案有什么问题」→ 不是
pub const DEFAULT_BARE_REFERENCES: &[&str] = &[
    "上面那个", "上面这个", "上面那条", "上面这条", "刚才那个", "刚才这个",
    "这个", "那个", "这些", "那些", "它", "它们",
    "再说一遍", "再说一次", "重复一遍", "展开说说", "详细说说", "举个例子",
    "继续刚才的", "接着说",
];

/// 归一化：去空白、去尾部标点、转小写。
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '，' | '。' | '、' | '！' | '？' | '；' | '：' | ',' | '.' | '!' | '?' | ';' | ':' => '\u{0}',
            _ => c.to_ascii_lowercase(),
        })
        .filter(|c| *c != '\u{0}')
        .collect()
}

/// 判定这条文本是不是碎片。
///
/// 返回 `Some(reason)` 表示是碎片，`None` 表示不是。
pub fn is_fragment(text: &str, cfg: &FragmentConfig) -> Option<FragmentReason> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(FragmentReason::Empty);
    }

    // ① 极短
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() <= cfg.hard_max_chars {
        return Some(FragmentReason::TooShort(chars.len()));
    }

    let norm = normalize(trimmed);

    // ② 应答白名单（整条匹配）
    if cfg.ack_whitelist_enabled && ack_matches(&norm, cfg) {
        return Some(FragmentReason::Acknowledgement);
    }

    // ③ 裸引用（整条匹配）
    if cfg.bare_reference_enabled && bare_reference_matches(&norm, cfg) {
        return Some(FragmentReason::BareReference);
    }

    // 「第2条」「第 3 点」这类，整条匹配 `第 + 数字 + 量词`
    if cfg.bare_reference_enabled && is_numbered_reference(&norm) {
        return Some(FragmentReason::BareReference);
    }

    // ④ 去停用字后剩不下东西
    if cfg.min_content_chars > 0 {
        let remaining = count_content_chars(trimmed);
        if remaining <= cfg.min_content_chars {
            return Some(FragmentReason::NoContent(remaining));
        }
    }

    None
}

/// 应答词匹配：配置里给了就用配置的，否则用内置默认表。
fn ack_matches(norm: &str, cfg: &FragmentConfig) -> bool {
    match &cfg.ack_words {
        Some(words) => words.iter().any(|w| w == norm),
        None => DEFAULT_ACK_WORDS.contains(&norm),
    }
}

/// 裸引用词匹配。
fn bare_reference_matches(norm: &str, cfg: &FragmentConfig) -> bool {
    match &cfg.bare_references {
        Some(words) => words.iter().any(|w| w == norm),
        None => DEFAULT_BARE_REFERENCES.contains(&norm),
    }
}
/// `第2条` / `第 3 点` / `第4章` —— 整条只是编号，没有别的。
fn is_numbered_reference(norm: &str) -> bool {
    let Some(rest) = norm.strip_prefix('第') else {
        return false;
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return false;
    }
    let tail: String = rest.chars().skip(digits.len()).collect();
    matches!(tail.as_str(), "条" | "点" | "章" | "节" | "个" | "项" | "段")
}

/// 去掉停用字与标点后，还剩几个字符。
///
/// 复用 `tier::information_density` 的停用字表，保证两处判据一致——
/// 否则会出现「密度说没信息、碎片判定说有内容」的矛盾。
fn count_content_chars(text: &str) -> usize {
    // `information_density` 只给比例，这里要绝对数，所以复制它的过滤逻辑。
    // 抽公共函数会让 `information_density` 多一次分配，而它在热路径上
    // （每轮归档都调），所以接受这点重复。
    text.chars()
        .filter(|c| !c.is_whitespace() && !crate::tier::is_stop_char(*c))
        .count()
}

/// 碎片原因（用于可观测性与调试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentReason {
    /// 空文本
    Empty,
    /// ① 太短（字符数）
    TooShort(usize),
    /// ② 纯应答
    Acknowledgement,
    /// ③ 裸引用
    BareReference,
    /// ④ 去停用字后剩余字符数
    NoContent(usize),
}

impl FragmentReason {
    /// 稳定的短标签，用于指标与日志。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::TooShort(_) => "too_short",
            Self::Acknowledgement => "ack",
            Self::BareReference => "bare_ref",
            Self::NoContent(_) => "no_content",
        }
    }
}

/// 密度兜底：去停用字后内容够多，但密度仍然极低（全是虚词和标点）。
///
/// 与 `is_fragment` 分开，因为它们的语义不同：
/// - `is_fragment`：**不值得记**（没有命题）
/// - 这条：**有命题但信息稀疏**（如大段格式化空白），交给调用方决定
pub fn is_low_density(text: &str, threshold: f32) -> bool {
    information_density(text) < threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frag(t: &str) -> bool {
        is_fragment(t, &FragmentConfig::default()).is_some()
    }

    // ---------------------------------------------------------- ① 极短

    #[test]
    fn hard_max_chars() {
        assert!(frag(""));
        assert!(frag("好"));
        assert!(frag("嗯"));
        assert!(frag("ok"));
        assert!(frag("1"));
        // 3 字符不再被第 ① 层拦
        assert!(!frag("为啥"));
        assert!(!frag("502"));
    }

    // ---------------------------------------------------------- ② 应答

    #[test]
    fn acknowledgement_whole_match() {
        assert!(frag("好的"));
        assert!(frag("好的。"));
        assert!(frag("收到！"));
        assert!(frag("明白了"));
        assert!(frag("谢谢"));
        assert!(frag("OK"));
        assert!(frag("got it"));
    }

    #[test]
    fn acknowledgement_not_substring() {
        // 含应答词但整条不是应答 → 不是碎片
        assert!(!frag("好的，那我们开始吧"));
        assert!(!frag("明白了，问题在缓存层"));
        assert!(!frag("谢谢，不过我还想问一下 MVCC"));
    }

    #[test]
    fn acknowledgement_keeps_ambiguous_short_answers() {
        // 「对」「是」「行」刻意不在白名单：技术讨论里常是有效确认的省略
        assert!(!frag("对，就是这个原因"));
        // 单字已被第 ① 层拦，这里验证 2 字组合不被误伤
        assert!(!frag("对的"));
    }

    // ---------------------------------------------------------- ③ 裸引用

    #[test]
    fn bare_reference_whole_match() {
        assert!(frag("第2条"));
        assert!(frag("第 3 点"));
        assert!(frag("上面那个"));
        assert!(frag("再说一遍"));
        assert!(frag("展开说说"));
    }

    #[test]
    fn bare_reference_with_content_is_not_fragment() {
        assert!(!frag("第2条说的什么"));
        assert!(!frag("上面那个方案有什么问题"));
        assert!(!frag("展开说说缓存穿透"));
    }

    // ---------------------------------------------------------- ④ 无内容

    #[test]
    fn no_content_layer_is_off_by_default() {
        // 第 ④ 层默认关闭（停用字表有缺陷），所以「好的呀」不判碎片
        assert!(!frag("好的呀"));
        // 显式打开后才会判
        let cfg = FragmentConfig {
            min_content_chars: 1,
            ..FragmentConfig::default()
        };
        assert!(frag_with("好的呀", &cfg));
    }

    #[test]
    fn short_but_informative_is_not_fragment() {
        assert!(!frag("什么是 MVCC"));
        assert!(!frag("502 什么意思"));
        assert!(!frag("用 Rust 写"));
        assert!(!frag("为什么 OOM"));
    }

    // ---------------------------------------------------------- 配置

    #[test]
    fn config_can_disable_layers() {
        let cfg = FragmentConfig {
            hard_max_chars: 0,
            ack_whitelist_enabled: false,
            bare_reference_enabled: false,
            min_content_chars: 0,
            ..FragmentConfig::default()
        };
        // 全部关掉后，连「好」都不判碎片
        assert!(!frag_with("好", &cfg));
    }

    fn frag_with(t: &str, cfg: &FragmentConfig) -> bool {
        is_fragment(t, cfg).is_some()
    }

    #[test]
    fn reason_is_specific() {
        assert_eq!(
            is_fragment("好", &FragmentConfig::default()),
            Some(FragmentReason::TooShort(1))
        );
        assert_eq!(
            is_fragment("收到", &FragmentConfig::default()),
            Some(FragmentReason::Acknowledgement)
        );
        assert_eq!(
            is_fragment("第2条", &FragmentConfig::default()),
            Some(FragmentReason::BareReference)
        );
    }
}
