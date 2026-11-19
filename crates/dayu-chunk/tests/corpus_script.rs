//! 文体判定的回归测试。
//!
//! 用 `tests/corpus/` 里的真实语料验证 `detect_script` 不会退化。
//! 判据的实测依据见 `docs/14` 12.11：文言/白话密度比，阈值 1.2。

use std::path::Path;

use dayu_chunk::{ScriptKind, detect_script};

fn corpus(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", path.display()))
}

/// (文件名, 期望类型)。文件名带 `*` 的是合成语料。
const CASES: &[(&str, ScriptKind)] = &[
    // 中医典籍：全部文言
    ("tcm_shanghan.txt", ScriptKind::ClassicalChinese),
    ("tcm_piwei.txt", ScriptKind::ClassicalChinese),
    ("tcm_bencao.txt", ScriptKind::ClassicalChinese),
    // 小说：三国是文言，红楼/西游是带文言腔的白话
    ("novel_sanguo.txt", ScriptKind::ClassicalChinese),
    ("novel_honglou.txt", ScriptKind::ModernChinese),
    ("novel_xiyou.txt", ScriptKind::ModernChinese),
    ("dialogue_novel.txt", ScriptKind::ModernChinese),
    // 现代语料
    ("dialogue.txt", ScriptKind::ModernChinese),
    ("dialogue_tech.txt", ScriptKind::ModernChinese),
    ("doc.md", ScriptKind::ModernChinese),
    // 代码
    ("code.rs", ScriptKind::Code),
    ("code_go.txt", ScriptKind::Code),
    ("code_js.txt", ScriptKind::Code),
    ("code_python.txt", ScriptKind::Code),
    ("code_python_stdlib.txt", ScriptKind::Code),
    // 日志
    ("nginx.log", ScriptKind::Log),
    ("log_json_real.txt", ScriptKind::Log),
    ("log_json.txt", ScriptKind::Log),
    ("log_exception.txt", ScriptKind::Log),
];

#[test]
fn corpus_script_detection() {
    let mut failures = Vec::new();
    for (name, expected) in CASES {
        let text = corpus(name);
        let actual = detect_script(&text);
        if actual != *expected {
            failures.push(format!("{name}: 期望 {expected:?}，实际 {actual:?}"));
        }
    }
    assert!(failures.is_empty(), "文体判定回归：\n{}", failures.join("\n"));
}

#[test]
fn classical_corpus_gets_lower_theta_break() {
    // 文言语料的推荐阈值必须低于现代白话，否则「自动调整」没有意义。
    let classical = ScriptKind::ClassicalChinese.recommended_theta_break();
    let modern = ScriptKind::ModernChinese.recommended_theta_break();
    assert!(classical < modern, "文言阈值 {classical} 应低于白话 {modern}");
}

#[test]
fn every_corpus_file_is_covered() {
    // 防止新增语料后忘记加判定断言。
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("读 corpus 目录失败") {
        let Ok(entry) = entry else { continue };
        let name = entry
            .file_name()
            .to_string_lossy()
            .to_string();
        let ext = name
            .rsplit('.')
            .next()
            .unwrap_or("");
        if !matches!(ext, "txt" | "log" | "md" | "rs") {
            continue;
        }
        if !CASES
            .iter()
            .any(|(f, _)| *f == name)
        {
            missing.push(name);
        }
    }
    assert!(missing.is_empty(), "以下语料没有判定断言，请加到 CASES：{missing:?}");
}
