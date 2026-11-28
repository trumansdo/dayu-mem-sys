//! 文本类型判定。
//!
//! 用途是给不同文体选合适的 `theta_break`。文言文句内语义跨度大，
//! 用现代白话的 0.5 切不准——小说-三国是 11 个语料里唯一没拿到
//! 段间区分度 100% 的叙事文本（92.4%，见 docs/33 12.9）。
//!
//! 判定只用字符构成和行首模式，不做嵌入，所以可以在切分前调用。

/// 文本类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    /// 文言：虚词密度高（之乎者也矣焉哉）。
    ClassicalChinese,
    /// 现代中文白话。
    ModernChinese,
    /// 源代码：括号分号密度高、ASCII 字母占比中等。
    Code,
    /// 程序日志：行首是时间戳或级别。
    Log,
    /// 拉丁字母文本。
    Latin,
}

impl ScriptKind {
    /// 该类型推荐的 `theta_break`。
    ///
    /// | 类型 | 值 | 依据 |
    /// |:--|--:|:--|
    /// | 文言 | 0.35 | 句内语义跨度大，需更敏感 |
    /// | 代码 | 0.6 | 块边界清晰，不需要太敏感 |
    /// | 日志 | 0.8 | 单行独立，切碎反而有害 |
    /// | 其他 | 0.5 | 默认 |
    #[must_use]
    pub fn recommended_theta_break(self) -> f32 {
        match self {
            Self::ClassicalChinese => 0.35,
            Self::Code => 0.6,
            Self::Log => 0.8,
            Self::ModernChinese | Self::Latin => 0.5,
        }
    }
}

/// 文言虚词。只收高频且几乎不出现在现代白话里的。
const CLASSICAL_MARKERS: &[char] =
    &['之', '乎', '者', '也', '矣', '焉', '哉', '乃', '曰', '兮', '蓋', '盖', '則', '则'];

/// 白话标记词。用来把「带文言腔的白话」（红楼梦）和真文言区分开。
const MODERN_MARKERS: &[char] = &['的', '了', '着', '我', '你', '他', '她', '这', '那', '们', '不', '是'];

/// 文言/白话密度比的下限。
///
/// 实测（4000 字符样本，`tests/corpus/`）：
///
/// | 语料 | 文言% | 白话% | 比值 |
/// |:--|--:|--:|--:|
/// | 本草備要 | 8.9 | 1.4 | 6.4 |
/// | 傷寒論 | 9.9 | 1.8 | 5.5 |
/// | 脾胃論 | 7.5 | 3.7 | 2.0 |
/// | 三国演义 | 3.6 | 2.4 | 1.5 |
/// | 西游记 | 2.3 | 7.7 | 0.30 |
/// | 红楼梦 | 2.1 | 7.6 | 0.28 |
///
/// 1.2 落在三国（1.5）和西游（0.30）之间，两侧都有余量。
/// 单看「文言占 CJK 比」不行——红楼梦也有 2.1%，会误判。
const CLASSICAL_RATIO_THRESHOLD: f64 = 1.2;

/// 代码符号。只收在自然语言里罕见的。
const CODE_SYMBOLS: &[char] =
    &['{', '}', '(', ')', '[', ']', ';', '=', '<', '>', '&', '|', '+', '*', '/', '#', '@', '\\'];

/// 判定文本类型。
///
/// 判定顺序有讲究：日志和代码的判据比中文更「硬」（行首模式、符号密度），
/// 先判它们可以避免中文规则误伤。日志必须排在代码前面——nginx 错误日志
/// 含 `()` `#`，符号密度会误判成代码。文言和现代白话只能靠虚词密度区分，
/// 放在最后。
#[must_use]
pub fn detect_script(text: &str) -> ScriptKind {
    let sample: String = text
        .chars()
        .take(4000)
        .collect();
    if sample.trim().is_empty() {
        return ScriptKind::ModernChinese;
    }

    let total = sample
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    if total == 0 {
        return ScriptKind::ModernChinese;
    }

    let cjk = sample
        .chars()
        .filter(|c| is_cjk(*c))
        .count();
    let ascii_alpha = sample
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .count();
    let code_syms = sample
        .chars()
        .filter(|c| CODE_SYMBOLS.contains(c))
        .count();

    // 日志先于代码：nginx 错误日志里有 `()` 和 `#`，符号密度会误判成代码。
    // 行首的时间戳/级别模式比符号密度更特征。
    if looks_like_log(text) {
        return ScriptKind::Log;
    }

    // 代码：符号密度高，且不是纯符号堆（有字母）
    if code_syms * 100 >= total * 3 && ascii_alpha * 10 >= total * 3 {
        return ScriptKind::Code;
    }

    // 拉丁文本
    if ascii_alpha * 10 >= total * 9 {
        return ScriptKind::Latin;
    }

    // 中文：区分文言与白话
    if cjk * 10 >= total * 3 {
        let classical = sample
            .chars()
            .filter(|c| CLASSICAL_MARKERS.contains(c))
            .count();
        let modern = sample
            .chars()
            .filter(|c| MODERN_MARKERS.contains(c))
            .count();

        // 纯文言（没有白话标记词）只要出现文言虚词就判文言。
        // 否则按比值判：红楼梦是带文言腔的白话，比值 0.28，不能算文言。
        let is_classical =
            if modern == 0 { classical > 0 } else { classical as f64 > modern as f64 * CLASSICAL_RATIO_THRESHOLD };

        return if is_classical { ScriptKind::ClassicalChinese } else { ScriptKind::ModernChinese };
    }

    // 兜底：混合文本按现代中文处理
    ScriptKind::ModernChinese
}

/// 中日韩统一表意文字（含扩展 A）。
fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

/// 前 20 行里是否过半是「时间戳/级别」开头。
fn looks_like_log(text: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(20)
        .collect();
    if lines.is_empty() {
        return false;
    }

    let hits = lines
        .iter()
        .filter(|l| is_log_line(l))
        .count();
    hits * 2 >= lines.len()
}

fn is_log_line(line: &str) -> bool {
    let l = line.trim_start();

    // 2026-11-14 14:00:00 / 2026-11-15T10:00:33.412Z
    if l.starts_with("20") && l.len() > 10 {
        let head: String = l.chars().take(19).collect();
        if head.contains('-') && (head.contains(':') || head.contains('T')) {
            return true;
        }
    }

    // [error] / [INFO]
    if l.starts_with('[') && l.contains(']') {
        return true;
    }

    // INFO 2026-... / ERROR ...
    for level in ["INFO", "WARN", "ERROR", "DEBUG", "TRACE", "FATAL"] {
        if l.starts_with(level) {
            return true;
        }
    }

    // {"ts":... 结构化日志
    if l.starts_with('{') && l.contains("\"ts\"") {
        return true;
    }

    // 堆栈帧：`    at com.example.Foo.bar(Foo.java:142)` / `Caused by: ...` / `    ... 3 more`
    // Java 异常日志里堆栈行占绝大多数，不识别它们会让整份日志被当成普通文本。
    if l.starts_with("at ") && l.ends_with(')') && l.contains('(') {
        return true;
    }
    if l.starts_with("Caused by:") || (l.starts_with("... ") && l.ends_with("more")) {
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_classical_chinese() {
        let text = "　　卻說曹操屯兵於官渡，袁紹引兵十萬，前來攻許。操問計於荀彧，彧曰：\
                    「紹兵雖眾，而法令不整，此其所以敗也。明公神武，何憂不克？」\
                    操乃大喜，遂定計焉。";
        assert_eq!(detect_script(text), ScriptKind::ClassicalChinese);
    }

    #[test]
    fn detects_modern_chinese() {
        let text = "我今天去超市买了点水果，结果发现苹果涨价了。收银员说最近物流成本高，\
                    很多商品都调价了。我只好少买一些。";
        assert_eq!(detect_script(text), ScriptKind::ModernChinese);
    }

    #[test]
    fn detects_code() {
        let text = "fn main() {\n    let x = vec![1, 2, 3];\n    for i in x.iter() {\n        \
                    println!(\"{}\", i);\n    }\n}";
        assert_eq!(detect_script(text), ScriptKind::Code);
    }

    #[test]
    fn detects_log() {
        let text = "2026-11-14 14:00:00 [error] 12345#0: *1000 connect() failed\n\
                    2026-11-14 14:00:01 [crit] 12345#0: *1001 upstream closed\n\
                    2026-11-14 14:01:02 [crit] 12345#0: *1002 recv() failed";
        assert_eq!(detect_script(text), ScriptKind::Log);
    }

    #[test]
    fn detects_latin() {
        let text = "The quick brown fox jumps over the lazy dog. \
                    This is a plain English paragraph with no CJK characters.";
        assert_eq!(detect_script(text), ScriptKind::Latin);
    }

    #[test]
    fn empty_text_falls_back_to_modern() {
        assert_eq!(detect_script(""), ScriptKind::ModernChinese);
        assert_eq!(detect_script("   \n\t  "), ScriptKind::ModernChinese);
    }

    #[test]
    fn recommended_theta_break_values() {
        assert!((ScriptKind::ClassicalChinese.recommended_theta_break() - 0.35).abs() < 1e-6);
        assert!((ScriptKind::Code.recommended_theta_break() - 0.6).abs() < 1e-6);
        assert!((ScriptKind::Log.recommended_theta_break() - 0.8).abs() < 1e-6);
        assert!((ScriptKind::ModernChinese.recommended_theta_break() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn classical_ratio_threshold() {
        // 文言虚词多、白话标记少 → 文言
        let text: String = "之".repeat(30) + &"其".repeat(20) + &"天".repeat(50);
        assert_eq!(detect_script(&text), ScriptKind::ClassicalChinese);
    }

    #[test]
    fn classical_flavored_vernacular_is_not_classical() {
        // 红楼梦式：少量文言虚词 + 大量白话标记词
        let text: String = "之".repeat(2) + &"的".repeat(8) + &"我".repeat(6) + &"天".repeat(84);
        assert_eq!(detect_script(&text), ScriptKind::ModernChinese);
    }

    #[test]
    fn pure_classical_without_modern_markers() {
        // 没有白话标记词时，只要出现文言虚词就判文言
        let text: String = "天地玄黃宇宙洪荒日月盈昃辰宿列張".to_string() + &"之".repeat(5);
        assert_eq!(detect_script(&text), ScriptKind::ClassicalChinese);
    }
}
