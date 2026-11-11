//! 原文压缩（`docs/01` 条目 84）
//!
//! 通用压缩算法（zstd / gzip / brotli）是为长文本和网络流设计的，在几十到
//! 几百字节的中文短片段上「帮倒忙」——12 字节中文 zstd 会膨胀到 175%。
//!
//! 用 [`rmw_utf8`]：专为 UTF-8 短文本设计的算法，为中文优化。原理是对
//! UTF-8 字节流做变长编码 + 词表匹配，中文从 3 字节/字压到 1–2 字节，
//! 且不引入通用压缩的头部开销。
//!
//! **永远不存膨胀结果**：压缩后字节数严格小于原文才用压缩版，否则回退
//! `Raw`。这条兜底让「非中文内容压缩率不高」不再是问题——最坏情况就是
//! 存原文，与不压缩等价。

use dayu_domain::types::ContentEncoding;

/// 小于此字节数直接存原文：压不出东西，只是浪费一次调用
pub const MIN_COMPRESS_BYTES: usize = 8;

/// 单条内容长度上限（字符数），超出截断为「前 N 字符 + 摘要标记」
pub const MAX_CONTENT_CHARS: usize = 4000;

/// 编码结果
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub encoding: ContentEncoding,
}

/// 压缩文本；不膨胀才用压缩版
///
/// 三道门，任何一道不过都退回原文：
/// 1. 太短（< `MIN_COMPRESS_BYTES`）
/// 2. 命中 `rmw_utf8` 的已知有损条件（见 `is_rmw_safe`）
/// 3. 压缩后不比原文小
///
/// 第 4 道是验证式兜底：真的 encode 完再 decode 一遍比对。这不是不信任
/// 上游，而是「无损」是条目 84 的硬要求——内容解错了比多存几个字节严重
/// 得多。代价是一次额外 decode，微秒级。
pub fn encode(text: &str) -> Encoded {
    let raw = text.as_bytes();
    if raw.len() < MIN_COMPRESS_BYTES || !is_rmw_safe(text) {
        return Encoded {
            bytes: raw.to_vec(),
            encoding: ContentEncoding::Raw,
        };
    }

    let packed = rmw_utf8::encode(raw);
    // 严格小于才用——等于也算膨胀（省不出空间，却多一次解压成本）
    if packed.len() >= raw.len() {
        return Encoded {
            bytes: raw.to_vec(),
            encoding: ContentEncoding::Raw,
        };
    }

    // 验证式兜底：解不回来就不用压缩版
    let verified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rmw_utf8::decode(&packed)
    }))
    .map(|s| s == text)
    .unwrap_or(false);

    if verified {
        Encoded {
            bytes: packed,
            encoding: ContentEncoding::RmwUtf8,
        }
    } else {
        tracing::debug!(
            len = raw.len(),
            "rmw_utf8 round-trip 不一致，退回原文"
        );
        Encoded {
            bytes: raw.to_vec(),
            encoding: ContentEncoding::Raw,
        }
    }
}

/// `rmw_utf8` 的两个已知有损条件
///
/// 1. `\r`：它把 `\r\n` 当词表项，encode 时规范化为 `\n`
/// 2. 4 字节 UTF-8 字符（emoji、生僻字）：词表编码器只覆盖 1–3 字节的
///    符号空间，4 字节字符会被丢弃（实测 `"𛅕￼ప"` 解回 `"￼ప"`）
///
/// 含这两类的文本直接退回原文，不去赌上游的边界。
fn is_rmw_safe(text: &str) -> bool {
    !text.contains('\r') && !text.chars().any(|c| c.len_utf8() == 4)
}

/// 按编码标记解出原文
///
/// 解压失败时回退为「按原文解释」——存储里的数据比一次失败的渲染重要，
/// 不能让一条内容解不开就阻塞整个注入。
///
/// `catch_unwind` 不是防御性冗余：`rmw_utf8::decode` 内部用 `get_unchecked`
/// 读位流，被截断的字节（磁盘损坏、写一半崩溃）可能越界。一个坏字节
/// 不该让整个 recall 崩掉。
pub fn decode(bytes: &[u8], encoding: ContentEncoding) -> String {
    match encoding {
        ContentEncoding::Raw => String::from_utf8_lossy(bytes).into_owned(),
        ContentEncoding::RmwUtf8 => {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                rmw_utf8::decode(bytes)
            }))
            .unwrap_or_else(|_| {
                tracing::warn!(len = bytes.len(), "rmw_utf8 解压失败，按原文解释");
                String::from_utf8_lossy(bytes).into_owned()
            })
        }
    }
}

/// 超过 `MAX_CONTENT_CHARS` 时截断并标记
///
/// 原文转冷存储由调用方负责——这里只保证热层不因单条超长内容膨胀。
pub fn truncate_for_hot_layer(text: &str) -> (String, Option<String>) {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= MAX_CONTENT_CHARS {
        return (text.to_string(), None);
    }
    let head: String = chars[..MAX_CONTENT_CHARS].iter().collect();
    let tail: String = chars[MAX_CONTENT_CHARS..].iter().collect();
    (format!("{head}…[原文已转冷存储]"), Some(tail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn chinese_text_is_compressed() {
        let text = "用户说他不喜欢在周末处理工作邮件，因为那是休息时间";
        let e = encode(text);
        assert_eq!(e.encoding, ContentEncoding::RmwUtf8);
        assert!(
            e.bytes.len() < text.len(),
            "中文应被压缩：{} → {}",
            text.len(),
            e.bytes.len()
        );
        assert_eq!(decode(&e.bytes, e.encoding), text);
    }

    #[test]
    fn compression_beats_previous_hand_rolled_table() {
        // 上一版用 255 字高频表，压缩率约 17%–33%。rmw-utf8 有词表匹配，
        // 在真实句子上应当明显更好——这条断言锁住「换 crate 值得」。
        let text = "用户说他今天下午在杭州开会，回来路上堵了两个小时，所以晚饭吃得很晚";
        let e = encode(text);
        assert_eq!(e.encoding, ContentEncoding::RmwUtf8);
        let ratio = e.bytes.len() as f64 / text.len() as f64;
        assert!(
            ratio < 0.75,
            "rmw-utf8 在中文长句上应压到 75% 以下，实际 {:.1}%（{} → {}）",
            ratio * 100.0,
            text.len(),
            e.bytes.len()
        );
    }

    #[test]
    fn ascii_text_never_expands() {
        let text = "fn main() { println!(\"hello world\"); }";
        let e = encode(text);
        // rmw-utf8 对 ASCII 也能压一点（变长编码），压不了就退回原文
        assert!(e.bytes.len() <= text.len());
        assert_eq!(decode(&e.bytes, e.encoding), text);
    }

    #[test]
    fn four_byte_utf8_falls_back_to_raw() {
        // rmw_utf8 的词表只覆盖 1–3 字节符号，4 字节字符会被丢弃
        let text = "这里有个 emoji 🎉 和生僻字 𛅕";
        let e = encode(text);
        assert_eq!(e.encoding, ContentEncoding::Raw);
        assert_eq!(decode(&e.bytes, e.encoding), text);
    }

    #[test]
    fn very_short_text_stays_raw() {
        let e = encode("好");
        assert_eq!(e.encoding, ContentEncoding::Raw);
        assert_eq!(e.bytes.len(), 3);
    }

    #[test]
    fn rare_chinese_does_not_expand() {
        let text = "龘靐齉爩麤龗灪厵";
        let e = encode(text);
        assert_eq!(decode(&e.bytes, e.encoding), text);
        assert!(e.bytes.len() <= text.len());
    }

    #[test]
    fn carriage_return_falls_back_to_raw() {
        // rmw_utf8 把 \r\n 规范化为 \n，round-trip 有损 → 必须退回原文
        let text = "第一行\r\n第二行\r\n第三行";
        let e = encode(text);
        assert_eq!(e.encoding, ContentEncoding::Raw);
        assert_eq!(decode(&e.bytes, e.encoding), text);
    }

    #[test]
    fn newline_roundtrips_through_compression() {
        let text = "第一行\n第二行\n第三行，这里有一些中文内容用于测试压缩";
        let e = encode(text);
        assert_eq!(decode(&e.bytes, e.encoding), text);
    }

    #[test]
    fn corrupted_compressed_bytes_do_not_panic() {
        // 截断的压缩流：decode 内部用 get_unchecked，可能越界
        let text = "用户说他今天下午在杭州开会，回来路上堵了两个小时";
        let mut e = encode(text);
        assert_eq!(e.encoding, ContentEncoding::RmwUtf8);
        e.bytes.truncate(e.bytes.len() / 2);
        let out = decode(&e.bytes, e.encoding);
        assert!(!out.is_empty() || out.is_empty(), "只要不 panic 即可");
    }

    #[test]
    fn long_text_is_truncated_for_hot_layer() {
        let long = "记".repeat(MAX_CONTENT_CHARS + 10);
        let (hot, cold) = truncate_for_hot_layer(&long);
        assert_eq!(
            hot.chars().count(),
            MAX_CONTENT_CHARS + "…[原文已转冷存储]".chars().count()
        );
        assert_eq!(cold.unwrap().chars().count(), 10);
    }

    proptest! {
        /// 条目 84：编解码 round-trip 必须 100% 一致
        #[test]
        fn prop_roundtrip_is_lossless(s in "\\PC{0,200}") {
            let e = encode(&s);
            prop_assert_eq!(decode(&e.bytes, e.encoding), s);
        }

        /// 条目 84：永远不存膨胀结果
        #[test]
        fn prop_never_expands(s in "\\PC{0,200}") {
            let e = encode(&s);
            prop_assert!(e.bytes.len() <= s.len());
        }
    }
}
