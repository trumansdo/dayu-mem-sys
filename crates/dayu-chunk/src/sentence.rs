//! 中文句子切分。
//!
//! 只负责「把连续文本切成句子」，不做语义判断。语义边界由 [`crate::boundary`]
//! 在句子上再做一层。
//!
//! 三个保护规则：
//! 1. 代码块（成对 ```）整体不切——切开的代码是非法片段。
//! 2. 引号/括号内不切——`「你好。再见。」` 是一句，不是两句。
//! 3. 小数点不切——`3.14` 不是两句。
//!
//! 偏移不变量：`&text[s.start_byte..s.end_byte] == s.text`，由 `char_indices`
//! 保证落在 UTF-8 边界上。

use crate::config::ChunkConfig;

/// 一个句子及其在原文中的字节范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentence {
    pub text: String,
    pub start_byte: usize,
    pub end_byte: usize,
}

impl Sentence {
    /// 字符数（不是字节数）。
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }
}

/// 把文本切成句子。
///
/// 返回的句子按原文顺序排列，首尾不含空白，相邻句子之间的空白被丢弃。
/// 输入为空或全空白时返回空 `Vec`。
pub fn split_sentences(text: &str, cfg: &ChunkConfig) -> Vec<Sentence> {
    if text.trim().is_empty() {
        return Vec::new();
    }

    let code_ranges = code_block_ranges(text);
    let tables = table_ranges(text);
    let mut cuts = Vec::new();
    let mut quote_depth: i32 = 0;

    let mut iter = text.char_indices().peekable();

    while let Some((idx, ch)) = iter.next() {
        // 代码块内的字符不参与切分判断。
        if in_ranges(idx, &code_ranges) {
            continue;
        }

        quote_depth = (quote_depth + quote_delta(ch)).max(0);

        if quote_depth > 0 {
            continue;
        }

        if cfg.delimiters.contains(&ch) {
            // 表格行间的换行不是句界：表格是一个整体，切开就丢表头。
            if ch == '\n' && in_ranges(idx, &tables) {
                continue;
            }
            // `\n` 直接切；其余终止符切在字符之后。
            cuts.push(idx + ch.len_utf8());
            continue;
        }

        // 英文句末：`.!?;` 后跟空白（或到结尾）才切，且前面不是数字（保护 3.14）。
        if matches!(ch, '.' | '!' | '?' | ';') {
            let prev_is_digit = text[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_digit());
            let next_is_space_or_end = iter
                .peek()
                .is_none_or(|(_, c)| c.is_whitespace());
            if !prev_is_digit && next_is_space_or_end {
                cuts.push(idx + ch.len_utf8());
            }
        }
    }

    let mut sentences = build_sentences(text, &cuts);
    merge_short(&mut sentences, cfg.min_sentence_chars, text);
    sentences
}

/// 从切点列表构造 `Sentence`，去掉首尾空白并修正偏移。
fn build_sentences(text: &str, cuts: &[usize]) -> Vec<Sentence> {
    let mut out = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0usize;

    let boundaries = cuts
        .iter()
        .copied()
        .chain(std::iter::once(text.len()));
    for end in boundaries {
        if end <= start {
            continue;
        }
        let raw = &text[start..end];
        let trimmed_start = raw.len() - raw.trim_start().len();
        let trimmed_end = raw.trim_end().len();

        if trimmed_end > trimmed_start {
            let s = start + trimmed_start;
            let e = start + trimmed_end;
            debug_assert!(text.is_char_boundary(s) && text.is_char_boundary(e));
            out.push(Sentence {
                text: text[s..e].to_string(),
                start_byte: s,
                end_byte: e,
            });
        }
        start = end;
    }
    out
}

/// 把过短的句子并入前一句（首句则并入后一句）。
///
/// 目的：避免「好。」「继续。」这类碎片单独成句，后续语义合并会被它们污染。
///
/// 合并后的 `text` 直接取原文切片（`text[start..end]`），**不用空格拼接**：
/// 拼接会破坏 `&text[start_byte..end_byte] == s.text` 这个不变量，
/// 而该不变量是 无损还原（无损还原）的基础。
fn merge_short(sentences: &mut Vec<Sentence>, min_chars: usize, text: &str) {
    if sentences.len() <= 1 {
        return;
    }

    let mut merged: Vec<Sentence> = Vec::with_capacity(sentences.len());
    for s in sentences.drain(..) {
        // 先取长度，避免与 `last_mut()` 的可变借用冲突。
        let is_first = merged.len() == 1;
        match merged.last_mut() {
            // 当前句太短 → 并入前一句
            Some(prev) if s.char_len() < min_chars => {
                prev.text = text[prev.start_byte..s.end_byte].to_string();
                prev.end_byte = s.end_byte;
            }
            // 前一句是待并的短首句 → 当前句并入它
            Some(prev) if is_first && prev.char_len() < min_chars => {
                let start = prev.start_byte;
                merged.pop();
                merged.push(Sentence {
                    text: text[start..s.end_byte].to_string(),
                    start_byte: start,
                    end_byte: s.end_byte,
                });
            }
            _ => merged.push(s),
        }
    }

    *sentences = merged;
}

/// 成对 ``` 之间的字节区间（左闭右开）。
fn code_block_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    for (idx, _) in text.match_indices("```") {
        match open.take() {
            Some(start) => out.push((start, idx + 3)),
            None => open = Some(idx),
        }
    }
    // 未闭合的代码块延伸到文末。
    if let Some(start) = open {
        out.push((start, text.len()));
    }
    out
}

/// 连续 markdown 表格行的字节区间（左闭右开）。
///
/// 表格行判定：trim 后以 `|` 开头。至少连续 2 行才算表格——
/// 单行 `| x |` 可能只是正文里的管道符，不足以改变切分行为。
///
/// 表格行间的 `\n` 不是句界。否则每行被切成独立 sentence，
/// 装填时一旦超限就从中间断开，后面的行全丢表头。
pub(crate) fn table_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    let mut run_lines = 0usize;
    let mut offset = 0usize;

    for line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        if line
            .trim_start()
            .starts_with('|')
        {
            run_start.get_or_insert(line_start);
            run_lines += 1;
        } else {
            if let Some(start) = run_start.take()
                && run_lines >= 2
            {
                out.push((start, line_start));
            }
            run_lines = 0;
        }
    }
    if let Some(start) = run_start
        && run_lines >= 2
    {
        out.push((start, text.len()));
    }
    out
}

fn in_ranges(idx: usize, ranges: &[(usize, usize)]) -> bool {
    ranges
        .iter()
        .any(|&(s, e)| idx >= s && idx < e)
}

/// 引号/括号深度增量。只处理能明确区分开闭的成对符号——
/// 英文双引号 `"` 无法区分开闭，不参与（宁可少切，不可错切）。
fn quote_delta(ch: char) -> i32 {
    match ch {
        '「' | '『' | '（' | '【' | '《' | '“' | '(' | '[' | '{' => 1,
        '」' | '』' | '）' | '】' | '》' | '”' | ')' | ']' | '}' => -1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ChunkConfig {
        ChunkConfig::default()
    }

    #[test]
    fn empty_input_returns_empty() {
        assert!(split_sentences("", &cfg()).is_empty());
        assert!(split_sentences("   \n\t ", &cfg()).is_empty());
    }

    #[test]
    fn single_sentence_without_terminator() {
        let text = "这是一句没有句号的话";
        let s = split_sentences(text, &cfg());
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].text, text);
    }

    #[test]
    fn chinese_terminators_split() {
        // 这里只验「切分」，把 min_sentence_chars 调小避免合并干扰
        let c = ChunkConfig {
            min_sentence_chars: 1,
            ..ChunkConfig::default()
        };
        let text = "第一句话。第二句话！第三句话？";
        let s = split_sentences(text, &c);
        assert_eq!(
            s.len(),
            3,
            "实际：{:?}",
            s.iter()
                .map(|x| &x.text)
                .collect::<Vec<_>>()
        );
        assert_eq!(s[0].text, "第一句话。");
        assert_eq!(s[1].text, "第二句话！");
        assert_eq!(s[2].text, "第三句话？");
    }

    #[test]
    fn offsets_slice_back_to_text() {
        let text = "这是第一句话它足够长可以完全独立成句了。这是第二句话它也足够长能单独成段。这是第三句话同样不短。";
        for s in split_sentences(text, &cfg()) {
            assert_eq!(&text[s.start_byte..s.end_byte], s.text);
        }
    }

    #[test]
    fn quotes_protect_inner_terminators() {
        let text = "他说：「你好。再见。」然后走了。";
        let s = split_sentences(text, &cfg());
        // 「你好。再见。」内部的句号不切
        assert!(
            s.iter()
                .any(|x| x.text.contains("你好。再见。")),
            "引号内句号被错误切分：{:?}",
            s.iter()
                .map(|x| &x.text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn decimal_point_does_not_split() {
        let text = "圆周率是 3.14 左右的一个常数，这句子够长了吧。";
        let s = split_sentences(text, &cfg());
        assert!(
            s.iter()
                .any(|x| x.text.contains("3.14")),
            "小数点被错误切分：{:?}",
            s.iter()
                .map(|x| &x.text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn code_block_is_not_split() {
        let text = "看这段代码：\n```rust\nfn main() {}\n```\n结束。";
        let s = split_sentences(text, &cfg());
        assert!(
            s.iter()
                .any(|x| x.text.contains("fn main() {}")),
            "代码块被切开：{:?}",
            s.iter()
                .map(|x| &x.text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn short_sentences_are_merged() {
        // 「好。」只有 2 字，应并入相邻句
        let text = "好。我们来看看这个问题的根因是什么。";
        let s = split_sentences(text, &cfg());
        assert_eq!(
            s.len(),
            1,
            "短句未合并：{:?}",
            s.iter()
                .map(|x| &x.text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn newline_splits_log_lines() {
        let text = "14:23:01 ERROR connection reset\n14:23:02 ERROR connection reset";
        let s = split_sentences(text, &cfg());
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn markdown_table_rows_are_not_split_by_newline() {
        // 表格行间的 \n 不是句界，否则每行成一句，超限时丢表头。
        let text = "\n| 药名 | 性味 | 归经 |\n|:--|:--|:--|\n| 甘草 | 甘平 | 心脾胃 |\n| 黄芪 | 甘温 | 脾肺 |\n";
        let s = split_sentences(text, &cfg());
        assert_eq!(
            s.len(),
            1,
            "表格被切成多句：{:?}",
            s.iter()
                .map(|x| &x.text)
                .collect::<Vec<_>>()
        );
        assert!(s[0].text.contains("甘草") && s[0].text.contains("黄芪"));
    }

    #[test]
    fn single_pipe_line_is_not_a_table() {
        // 单行管道符不算表格，\n 仍应切分。
        // 两句都超过 min_sentence_chars(20)，避免被 merge_short 合并干扰断言。
        let text =
            "第一行里带管道符 | 的普通文本内容，长度足够不会被合并\n第二行也是普通文本并且足够长，同样不会被合并";
        let s = split_sentences(text, &cfg());
        assert_eq!(
            s.len(),
            2,
            "单行管道符被误判成表格：{:?}",
            s.iter()
                .map(|x| &x.text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn table_and_prose_mixed() {
        let text = "下面是对比。\n\n| 方案 | 性能 |\n|:--|:--|\n| A | 快 |\n| B | 慢 |\n\n结论如上。";
        let s = split_sentences(text, &cfg());
        let joined: Vec<&str> = s
            .iter()
            .map(|x| x.text.as_str())
            .collect();
        // 表格必须完整落在一个 sentence 里。
        assert!(
            joined
                .iter()
                .any(|t| t.contains("| A |") && t.contains("| B |")),
            "表格被拆散：{joined:?}"
        );
    }
}
