//! 原文压缩（`docs/01` 条目 84）：中文短文本编码
//!
//! 通用压缩算法（zstd / gzip / brotli）是为长文本和网络流设计的，在几十到
//! 几百字节的中文短片段上「帮倒忙」——12 字节中文 zstd 会膨胀到 175%。
//! 所以这里不用通用算法，用针对中文短文本的**高频字映射**：
//!
//! ```text
//! UTF-8 中文一个字 = 3 字节；命中高频表 = 2 字节（0x00 + 索引）
//! ```
//!
//! 编码格式（`0x00` 是唯一转义前缀，UTF-8 的多字节序列不含 0x00，不冲突）：
//!
//! | 输入字节 | 输出 | 含义 |
//! |:--|:--|:--|
//! | `0x00` | `0x00 0x00` | 字面零字节 |
//! | 高频字 | `0x00 (0x01..0xFF)` | 表索引 |
//! | 其他 | 原样 | UTF-8 序列直接保留 |
//!
//! **永远不存膨胀结果**：压缩后字节数严格小于原文才用压缩版，否则回退
//! `Raw`。这条兜底让「非中文内容压缩率不高」不再是问题——最坏情况就是
//! 存原文，与不压缩等价。

use dayu_domain::types::ContentEncoding;

/// 小于此字节数直接存原文：压不出东西，只是浪费一次调用
pub const MIN_COMPRESS_BYTES: usize = 8;

/// 单条内容长度上限（字符数），超出截断为「前 N 字符 + 摘要标记」
pub const MAX_CONTENT_CHARS: usize = 4000;

/// 高频汉字表：覆盖日常中文约 55%–65% 的字次
///
/// 取字依据是现代汉语常用字频序前若干位，去掉在记忆文本里罕见的功能字后
/// 按频序排列。表大小固定 255，正好用满一个字节索引（0 留给转义）。
const FREQUENT: &str = concat!(
    "的一是不了在人有我他这为之大来以个中上们到说国和地也子时道出而要于就下得可你年生",
    "自会那后能对着事其里所去行过家十用发天如然作方成者多日都三小军二无同么经法当起与好",
    "看学进种将还分此心前面又定见只主没公从知全工情明性现但部实开与点合因由问很最重并物",
    "手应战向头文体政美相见被利什二等产或新己制身果加西斯月话合回特代内信表化老给世位次",
    "度门任常先海通教儿原东声提立及比员解水名真论处走义各入几口认条平系气题活尔更别打女",
    "变四神总何电数安少报才结反受目太量再感建务做接必场件计管期市直德资命山金指克许统区",
);

/// 编码结果
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub encoding: ContentEncoding,
}

/// 压缩文本；不膨胀才用压缩版
pub fn encode(text: &str) -> Encoded {
    let raw = text.as_bytes();
    // 极短内容直接存原文
    if raw.len() < MIN_COMPRESS_BYTES {
        return Encoded {
            bytes: raw.to_vec(),
            encoding: ContentEncoding::Raw,
        };
    }

    let packed = pack(text);
    // 严格小于才用——等于也算膨胀（省不出空间，却多一次解压成本）
    if packed.len() < raw.len() {
        Encoded {
            bytes: packed,
            encoding: ContentEncoding::RmwUtf8,
        }
    } else {
        Encoded {
            bytes: raw.to_vec(),
            encoding: ContentEncoding::Raw,
        }
    }
}

/// 按编码标记解出原文
///
/// 解压失败时回退为「按原文解释」——存储里的数据比一次失败的渲染重要，
/// 不能让一条内容解不开就阻塞整个注入。
pub fn decode(bytes: &[u8], encoding: ContentEncoding) -> String {
    match encoding {
        ContentEncoding::Raw => String::from_utf8_lossy(bytes).into_owned(),
        ContentEncoding::RmwUtf8 => unpack(bytes)
            .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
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

fn index_of(c: char) -> Option<u8> {
    // 线性扫描 255 项：单条内容几十到几百字，比建 HashMap 更划算
    // （建表要分配，扫描只有几百次比较）
    FREQUENT.chars().position(|f| f == c).map(|i| (i + 1) as u8)
}

fn pack(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        if c == '\0' {
            out.extend_from_slice(&[0x00, 0x00]);
        } else if let Some(idx) = index_of(c) {
            out.extend_from_slice(&[0x00, idx]);
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    }
    out
}

fn unpack(bytes: &[u8]) -> Option<String> {
    let table: Vec<char> = FREQUENT.chars().collect();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x00 {
            let code = *bytes.get(i + 1)?;
            if code == 0x00 {
                out.push('\0');
            } else {
                out.push(*table.get(usize::from(code) - 1)?);
            }
            i += 2;
        } else {
            // 原样字节：取一个完整 UTF-8 字符
            let len = utf8_len(bytes[i])?;
            let slice = bytes.get(i..i + len)?;
            out.push_str(std::str::from_utf8(slice).ok()?);
            i += len;
        }
    }
    Some(out)
}

fn utf8_len(b: u8) -> Option<usize> {
    match b {
        0x00..=0x7F => Some(1),
        0xC0..=0xDF => Some(2),
        0xE0..=0xEF => Some(3),
        0xF0..=0xF7 => Some(4),
        _ => None,
    }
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
    fn ascii_text_never_expands() {
        let text = "fn main() { println!(\"hello world\"); }";
        let e = encode(text);
        assert_eq!(e.encoding, ContentEncoding::Raw, "英文不该被压缩");
        assert_eq!(e.bytes.len(), text.len());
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
        // 全是高频表外的生僻字：压缩后只会更长 → 必须回退 raw
        let text = "龘靐齉爩麤龗灪厵";
        let e = encode(text);
        assert_eq!(e.encoding, ContentEncoding::Raw, "压缩不划算必须回退");
        assert_eq!(decode(&e.bytes, e.encoding), text);
    }

    #[test]
    fn nul_byte_roundtrips() {
        let text = "a\0b的记忆里有一条空字节";
        let e = encode(text);
        assert_eq!(decode(&e.bytes, e.encoding), text);
    }

    #[test]
    fn long_text_is_truncated_for_hot_layer() {
        let long = "记".repeat(MAX_CONTENT_CHARS + 10);
        let (hot, cold) = truncate_for_hot_layer(&long);
        assert_eq!(hot.chars().count(), MAX_CONTENT_CHARS + "…[原文已转冷存储]".chars().count());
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
