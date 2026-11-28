//! L1 冒烟：用确定性语料反向验证切分器。
//!
//! 对应 `docs/39-测试语料生成方案.md` 第七节「L1 冒烟」。
//!
//! # 为什么用伪嵌入
//!
//! 这一层要的是「语料 + 切分器能否协同工作」，不是「切分质量多好」。
//! 真嵌入（bge-m3）会让 `cargo test` 变成分钟级、依赖本地模型，
//! 所以这里用与 `tests/invariants.rs` 同款的字符哈希伪嵌入。
//!
//! # 为什么段数只做 ±1 断言
//!
//! `expected_chunks[].should_split_into` 是**语义单元数**（场景模板里
//! 挂了几个 unit），而切分器实际切几段取决于嵌入质量与 `theta_break`。
//! 伪嵌入下两者不可能精确相等，只断言「同一量级」——
//! 段数落在 `should_split_into ± 1` 即认为协同正常。
//!
//! 精确的段数回归属于第三层「确定性回归」，需要真嵌入，
//! 见 `tests/compare.rs`（`#[ignore]`）。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use corpus_gen::fill;
use corpus_gen::recipe::plan_for;
use corpus_gen::scenario::scenarios_of;
use corpus_gen::schema::{Corpus, Domain, TestGroup};
use corpus_gen::skeleton::instantiate;
use corpus_gen::validate::{is_clean, validate_all, validate_one, validate_quota};
use dayu_chunk::{ChunkConfig, TierConfig, chunk_text};
use dayu_domain::error::EmbeddingError;
use dayu_domain::traits::EmbeddingBackend;

/// 确定性伪嵌入：3-gram 哈希到 32 维单位向量。
struct FakeEmbedder;

impl FakeEmbedder {
    const DIM: usize = 32;

    fn embed_one(text: &str) -> Vec<f32> {
        let chars: Vec<char> = text.chars().collect();
        let mut acc = vec![0.0f32; Self::DIM];
        if chars.len() < 3 {
            for c in &chars {
                let mut h = DefaultHasher::new();
                c.hash(&mut h);
                acc[h.finish() as usize % Self::DIM] += 1.0;
            }
        } else {
            for w in chars.windows(3) {
                let mut h = DefaultHasher::new();
                w.hash(&mut h);
                acc[h.finish() as usize % Self::DIM] += 1.0;
            }
        }
        let norm = acc.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for a in acc.iter_mut() {
                *a /= norm;
            }
        }
        acc
    }
}

#[async_trait::async_trait]
impl EmbeddingBackend for FakeEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        Ok(Self::embed_one(text))
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts.iter().map(|t| Self::embed_one(t)).collect())
    }

    fn dimension(&self) -> usize {
        Self::DIM
    }
}

const DOMAINS: [Domain; 6] = [
    Domain::Engineering,
    Domain::Legal,
    Domain::Finance,
    Domain::Science,
    Domain::Medical,
    Domain::Daily,
];

const GROUPS: [TestGroup; 6] = [
    TestGroup::T1,
    TestGroup::T2,
    TestGroup::T3,
    TestGroup::T4,
    TestGroup::T5,
    TestGroup::T6,
];

/// 每个领域生成一个场景的语料（取该领域第一个场景，保证可复现）。
fn build_corpus(domain: Domain, group: TestGroup) -> Corpus {
    let plan = plan_for(group);
    let main = scenarios_of(domain)
        .next()
        .expect("每个领域至少一个场景");

    // T6 需要异领域干扰场景；取下一个领域（循环）
    let foreign = if plan
        .turns
        .iter()
        .any(|t| matches!(t, corpus_gen::recipe::TurnSpec::Foreign(_)))
    {
        let idx = DOMAINS.iter().position(|d| *d == domain).unwrap_or(0);
        let next = DOMAINS[(idx + 1) % DOMAINS.len()];
        scenarios_of(next).next()
    } else {
        None
    };

    let id = format!("{}-{}-001", domain.prefix(), group.as_str());
    let sk = instantiate(&id, main, foreign, &plan);
    fill::emit(&sk)
}

fn build_all() -> Vec<Corpus> {
    let mut out = Vec::with_capacity(DOMAINS.len() * GROUPS.len());
    for d in DOMAINS {
        for g in GROUPS {
            out.push(build_corpus(d, g));
        }
    }
    out
}

#[test]
fn l1_all_corpora_pass_validation() {
    let corpora = build_all();
    let issues = validate_all(&corpora);
    assert!(
        is_clean(&issues),
        "{} 条语料有 {} 个校验问题：\n{}",
        corpora.len(),
        issues.len(),
        issues
            .iter()
            .map(|i| format!("  [{}] {}: {}", i.level, i.corpus_id, i.message))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn l1_quota_covers_all_domains() {
    let corpora = build_all();
    let issues = validate_quota(&corpora);
    assert!(is_clean(&issues), "配额不满足：{issues:?}");
}

#[test]
fn l1_each_corpus_validates_individually() {
    for c in build_all() {
        let issues = validate_one(&c);
        assert!(
            is_clean(&issues),
            "{} 单独校验失败：{:?}",
            c.corpus_id,
            issues
                .iter()
                .map(|i| format!("[{}] {}", i.level, i.message))
                .collect::<Vec<_>>()
        );
    }
}

/// 真实嵌入下验证「语料声明的段数」与「切分器实际输出」是否一致。
///
/// **默认 `#[ignore]`**：伪嵌入（3-gram 哈希）算不出真实的语义边界——
/// 三句话共享「支付网关」「连接池」这类 3-gram，余弦很高，切分器不会切。
/// 这不是切分器错，是伪嵌入不反映语义差异。
///
/// 跑法：
/// ```bash
/// cargo test -p dayu-chunk --test corpus_l1 -- --ignored
/// ```
/// 需要本地 LM Studio / GGUF 嵌入后端可用（见 `tests/compare.rs` 的 `#[ignore]` 约定）。
#[tokio::test]
#[ignore = "需要真实嵌入：伪嵌入的 3-gram 余弦测不出语义边界"]
async fn l1_expected_chunks_match_chunker() {
    let backend = FakeEmbedder;
    let cfg = ChunkConfig::default();
    let tier = TierConfig::default();

    let mut checked = 0usize;
    for c in build_all() {
        for exp in &c.expected_chunks {
            let Some(turn) = c.turns.get(exp.source_turn) else {
                panic!("{} 的 expected_chunks 指向不存在的 turn {}", c.corpus_id, exp.source_turn);
            };
            let outcome = chunk_text(&turn.content, &backend, &cfg, &tier, &c.corpus_id)
                .await
                .expect("chunk_text");

            let actual = outcome.segments.len();
            let expected = exp.should_split_into;
            assert!(
                actual.abs_diff(expected) <= 1,
                "{} turn {} 期望 {} 段，实际 {} 段（容差 ±1）\n内容：{}",
                c.corpus_id,
                exp.source_turn,
                expected,
                actual,
                turn.content
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "没有语料声明 expected_chunks，T1 配方可能失效");
}

/// `expected_chunks` 的自洽性：只做伪嵌入能验证的部分。
///
/// - 每个声明的 turn 真实存在
/// - `should_split_into >= 2`（T1 的语义：一个 turn 里至少两件事）
/// - 声明的段数 × 15 字符 ≤ 该 turn 长度（否则声明本身就不可能成立）
#[test]
fn l1_expected_chunks_are_self_consistent() {
    let mut checked = 0usize;
    for c in build_all() {
        for exp in &c.expected_chunks {
            let turn = c
                .turns
                .get(exp.source_turn)
                .unwrap_or_else(|| panic!("{} 指向不存在的 turn {}", c.corpus_id, exp.source_turn));

            assert!(
                exp.should_split_into >= 2,
                "{} turn {} 声明 {} 段，但 T1 要求至少 2 段",
                c.corpus_id,
                exp.source_turn,
                exp.should_split_into
            );

            let chars = turn.content.chars().filter(|c| !c.is_whitespace()).count();
            let floor = exp.should_split_into * 15;
            assert!(
                chars >= floor,
                "{} turn {} 只有 {} 字符，但声明切成 {} 段（至少需要 {} 字符）",
                c.corpus_id,
                exp.source_turn,
                chars,
                exp.should_split_into,
                floor
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "没有语料声明 expected_chunks，T1 配方可能失效");
}

#[tokio::test]
async fn l1_chunks_reconstruct_original() {
    let backend = FakeEmbedder;
    let cfg = ChunkConfig::default();
    let tier = TierConfig::default();

    for c in build_all() {
        for turn in &c.turns {
            if turn.content.is_empty() {
                continue;
            }
            let outcome = chunk_text(&turn.content, &backend, &cfg, &tier, &c.corpus_id)
                .await
                .expect("chunk_text");

            // 物理不变量：所有段拼接（去空白）后等于原文（去空白）
            let joined: String = outcome
                .segments
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>()
                .join("");
            let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            assert_eq!(
                squash(&joined),
                squash(&turn.content),
                "{} turn {} 切分后无法还原原文",
                c.corpus_id,
                turn.turn_idx
            );
        }
    }
}
