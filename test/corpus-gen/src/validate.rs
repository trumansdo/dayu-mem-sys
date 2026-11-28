//! 四层校验：schema / 引用完整性 / evidence 子串 / 配额与多样性。
//!
//! 分层理由：每层的失败原因不同，修法也不同。
//! - L1 失败 = 生成代码有 bug
//! - L2 失败 = 配方引用了看不见的 turn
//! - L3 失败 = evidence 被编造（**最严重**）
//! - L4 失败 = 批量生成的配额或多样性不足
//!
//! 前两层在单条语料内可判，L4 必须看全量。

use crate::schema::{Corpus, Domain, TestGroup};
use std::collections::{HashMap, HashSet};
use std::fmt;

/// 校验层级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// 结构与类型
    Schema,
    /// 引用完整性
    Reference,
    /// evidence 是 content 子串
    Evidence,
    /// 配额与多样性
    Quota,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Level::Schema => "L1/schema",
            Level::Reference => "L2/reference",
            Level::Evidence => "L3/evidence",
            Level::Quota => "L4/quota",
        })
    }
}

/// 一条校验问题。
#[derive(Debug, Clone)]
pub struct Issue {
    pub level: Level,
    /// 空串表示问题属于全量层面（L4）
    pub corpus_id: String,
    pub message: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.corpus_id.is_empty() {
            write!(f, "[{}] {}", self.level, self.message)
        } else {
            write!(f, "[{}] {}: {}", self.level, self.corpus_id, self.message)
        }
    }
}

/// 去空白后比较用。
fn squeeze(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 校验单条语料（L1–L3）。
pub fn validate_one(c: &Corpus) -> Vec<Issue> {
    let mut out = Vec::new();
    let id = &c.corpus_id;

    // ---------- L1 schema ----------
    let expect_prefix = format!("{}-{}-", c.domain.prefix(), c.test_group.as_str());
    if !c.corpus_id.starts_with(&expect_prefix) {
        out.push(Issue {
            level: Level::Schema,
            corpus_id: id.clone(),
            message: format!("corpus_id 应以 `{expect_prefix}` 开头"),
        });
    }

    if c.turns.is_empty() {
        out.push(Issue {
            level: Level::Schema,
            corpus_id: id.clone(),
            message: "turns 为空".into(),
        });
    }

    for (i, t) in c.turns.iter().enumerate() {
        if t.turn_idx != i {
            out.push(Issue {
                level: Level::Schema,
                corpus_id: id.clone(),
                message: format!("turns[{i}].turn_idx={} 应为 {i}", t.turn_idx),
            });
        }
        if t.content.trim().is_empty() {
            out.push(Issue {
                level: Level::Schema,
                corpus_id: id.clone(),
                message: format!("turns[{i}].content 为空"),
            });
        }
    }

    // `at_turn == turns.len()` 合法：表示「所有轮都说完之后再问」。
    // `visible_turns()` 用 `min(len)` 截断，与这个语义一致。
    if c.probe.at_turn > c.turns.len() {
        out.push(Issue {
            level: Level::Schema,
            corpus_id: id.clone(),
            message: format!(
                "probe.at_turn={} 越界（turns.len()={}）",
                c.probe.at_turn,
                c.turns.len()
            ),
        });
    }

    if c.probe.query.trim().is_empty() {
        out.push(Issue {
            level: Level::Schema,
            corpus_id: id.clone(),
            message: "probe.query 为空".into(),
        });
    }

    if c.probe.expected_recall.is_empty() {
        out.push(Issue {
            level: Level::Schema,
            corpus_id: id.clone(),
            message: "expected_recall 为空，测不出任何东西".into(),
        });
    }

    // T1 必须有分块期望，其余组不该有
    match c.test_group {
        TestGroup::T1 if c.expected_chunks.is_empty() => out.push(Issue {
            level: Level::Schema,
            corpus_id: id.clone(),
            message: "T1 必须有 expected_chunks".into(),
        }),
        g if g != TestGroup::T1 && !c.expected_chunks.is_empty() => out.push(Issue {
            level: Level::Schema,
            corpus_id: id.clone(),
            message: format!("{g} 不该有 expected_chunks"),
        }),
        _ => {}
    }

    // T3 的 query 必须含指代词
    if c.test_group == TestGroup::T3 {
        const ANAPHORA: [&str; 6] = ["那个", "上次", "之前", "刚才", "上面", "第"];
        if !ANAPHORA.iter().any(|w| c.probe.query.contains(w)) {
            out.push(Issue {
                level: Level::Schema,
                corpus_id: id.clone(),
                message: format!("T3 query 缺指代词: {}", c.probe.query),
            });
        }
    }

    // ---------- L2 引用完整性 ----------
    let at = c.probe.at_turn;
    for (kind, list) in [
        ("expected_recall", &c.probe.expected_recall),
        ("expected_not_recall", &c.probe.expected_not_recall),
    ] {
        for (i, e) in list.iter().enumerate() {
            if e.source_turn >= at {
                out.push(Issue {
                    level: Level::Reference,
                    corpus_id: id.clone(),
                    message: format!(
                        "{kind}[{i}].source_turn={} 必须 < at_turn={at}",
                        e.source_turn
                    ),
                });
            }
            if e.reason.trim().is_empty() {
                out.push(Issue {
                    level: Level::Reference,
                    corpus_id: id.clone(),
                    message: format!("{kind}[{i}].reason 为空"),
                });
            }
        }
    }

    for (i, ch) in c.expected_chunks.iter().enumerate() {
        if ch.source_turn >= at {
            out.push(Issue {
                level: Level::Reference,
                corpus_id: id.clone(),
                message: format!(
                    "expected_chunks[{i}].source_turn={} 必须 < at_turn={at}",
                    ch.source_turn
                ),
            });
        }
        if ch.should_split_into == 0 {
            out.push(Issue {
                level: Level::Reference,
                corpus_id: id.clone(),
                message: format!("expected_chunks[{i}].should_split_into=0"),
            });
        }
    }

    // ---------- L3 evidence 子串（硬约束） ----------
    for (kind, list) in [
        ("expected_recall", &c.probe.expected_recall),
        ("expected_not_recall", &c.probe.expected_not_recall),
    ] {
        for (i, e) in list.iter().enumerate() {
            let Some(src) = c.turns.get(e.source_turn) else {
                // L2 已报，这里跳过避免重复
                continue;
            };
            if e.evidence.trim().is_empty() {
                out.push(Issue {
                    level: Level::Evidence,
                    corpus_id: id.clone(),
                    message: format!("{kind}[{i}].evidence 为空"),
                });
                continue;
            }
            if !squeeze(&src.content).contains(&squeeze(&e.evidence)) {
                out.push(Issue {
                    level: Level::Evidence,
                    corpus_id: id.clone(),
                    message: format!(
                        "{kind}[{i}].evidence 不是 turns[{}] 的子串: `{}`",
                        e.source_turn,
                        truncate(&e.evidence, 40)
                    ),
                });
            }
        }
    }

    // ---------- L3b 可定位性 ----------
    //
    // 光有「evidence 是 content 子串」还不够：如果 evidence 与 query 零重叠，
    // 那这条语料在测「碰巧整段相似」，不是在测「能不能从问题定位到证据」。
    // 两个必要条件：
    //   1. evidence 含至少一个核心实体词
    //   2. query 也含至少一个核心实体词
    if !c.key_words.is_empty() {
        let hit = |s: &str| c.key_words.iter().any(|k| !k.is_empty() && s.contains(k.as_str()));

        // T2 不检查 query：它的 query 是口语化的短问句，
        // 长文本是日志/病历/合同原文，两者措辞天然不同。
        // T2 测的正是「措辞差异很大时能否召回」，要求 query 含原文词就自相矛盾了。
        if c.test_group != TestGroup::T2 && !hit(&c.probe.query) {
            out.push(Issue {
                level: Level::Evidence,
                corpus_id: id.clone(),
                message: format!(
                    "query 不含任何核心实体词 {:?}: {}",
                    c.key_words, c.probe.query
                ),
            });
        }

        // 只查 `expected_recall`：`expected_not_recall` 是**干扰项**，
        // 它本来就不含核心实体词，要求它含反而是错的。
        for (i, e) in c.probe.expected_recall.iter().enumerate() {
            if !hit(&e.evidence) {
                out.push(Issue {
                    level: Level::Evidence,
                    corpus_id: id.clone(),
                    message: format!(
                        "expected_recall[{i}].evidence 不含核心实体词 {:?}: {}",
                        c.key_words, e.evidence
                    ),
                });
            }
        }
    }

    // 分块期望：块数 × 平均块长 ≈ turn 长度（容差 30%）
    //
    // 只对 `should_split_into >= 2` 检查：分 1 块就是整段，
    // 没有「切」的语义，短句分 1 块是正常的，不该报错。
    if let Some(cfg) = crate::validate::chunk_tolerance() {
        for ch in &c.expected_chunks {
            if ch.should_split_into < 2 {
                continue;
            }
            let Some(src) = c.turns.get(ch.source_turn) else {
                continue;
            };
            let total = src.content.chars().count();
            let avg = total as f64 / ch.should_split_into as f64;
            if avg < cfg.min_avg_chars {
                out.push(Issue {
                    level: Level::Evidence,
                    corpus_id: id.clone(),
                    message: format!(
                        "expected_chunks: {} 块 × 平均 {avg:.0} 字符 < 最小 {:.0}",
                        ch.should_split_into, cfg.min_avg_chars
                    ),
                });
            }
        }
    }

    out
}

fn truncate(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

/// 分块容差配置。
pub struct ChunkTolerance {
    pub min_avg_chars: f64,
}

/// 默认容差：平均块长不能小于 15 字符。
///
/// 中文一个分句常在 15–25 字符，切 3 块平均 19 是正常的。
/// 阈值定在 20 会把合法语料误杀（实测 `med-T1` 平均 19 就被卡）。
pub fn chunk_tolerance() -> Option<ChunkTolerance> {
    Some(ChunkTolerance {
        min_avg_chars: 15.0,
    })
}

/// 校验全量（L1–L4）。
pub fn validate_all(corpora: &[Corpus]) -> Vec<Issue> {
    let mut out = Vec::new();
    for c in corpora {
        out.extend(validate_one(c));
    }
    out.extend(validate_quota(corpora));
    out
}

/// L4：ID 唯一、配额、多样性。
pub fn validate_quota(corpora: &[Corpus]) -> Vec<Issue> {
    let mut out = Vec::new();

    // ID 唯一
    let mut seen = HashSet::new();
    for c in corpora {
        if !seen.insert(c.corpus_id.as_str()) {
            out.push(Issue {
                level: Level::Quota,
                corpus_id: c.corpus_id.clone(),
                message: "corpus_id 重复".into(),
            });
        }
    }

    // 每个 (领域, 组) 至少 1 条
    let mut counts: HashMap<(Domain, TestGroup), usize> = HashMap::new();
    for c in corpora {
        *counts.entry((c.domain, c.test_group)).or_insert(0) += 1;
    }
    for d in Domain::ALL {
        for g in TestGroup::ALL {
            let n = counts.get(&(d, g)).copied().unwrap_or(0);
            if n == 0 {
                out.push(Issue {
                    level: Level::Quota,
                    corpus_id: String::new(),
                    message: format!("{d}/{g} 一条都没有"),
                });
            }
        }
    }

    // 同 (领域, 组) 内 query 不应完全重复
    let mut queries: HashMap<(Domain, TestGroup), HashMap<String, usize>> = HashMap::new();
    for c in corpora {
        let m = queries.entry((c.domain, c.test_group)).or_default();
        *m.entry(c.probe.query.clone()).or_insert(0) += 1;
    }
    for ((d, g), m) in queries {
        for (q, n) in m {
            if n > 1 {
                out.push(Issue {
                    level: Level::Quota,
                    corpus_id: String::new(),
                    message: format!("{d}/{g} 有 {n} 条相同 query: {}", truncate(&q, 40)),
                });
            }
        }
    }

    // L6 多样性：同 (领域, 组) 内不应全部来自同一个场景
    //
    // 同一模板填 6 次槽只能测出「同一个句式的鲁棒性」，测不出泛化。
    // 要求至少 2 个不同场景，而不是「全不同」——`--count 3` 时
    // 场景池只有 2 个（每个领域 2 个场景），必然有重复。
    let mut scenarios: HashMap<(Domain, TestGroup), HashSet<&str>> = HashMap::new();
    for c in corpora {
        if !c.scenario.is_empty() {
            scenarios
                .entry((c.domain, c.test_group))
                .or_default()
                .insert(c.scenario.as_str());
        }
    }
    for ((d, g), set) in scenarios {
        let n = counts.get(&(d, g)).copied().unwrap_or(0);
        if n >= 2 && set.len() < 2 {
            out.push(Issue {
                level: Level::Quota,
                corpus_id: String::new(),
                message: format!(
                    "{d}/{g} 的 {n} 条语料全部来自同一个场景 `{}`",
                    set.iter().next().copied().unwrap_or("")
                ),
            });
        }
    }

    out
}

/// 是否全部通过。
pub fn is_clean(issues: &[Issue]) -> bool {
    issues.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Expectation, Probe, Role, Turn};

    fn base() -> Corpus {
        Corpus {
            corpus_id: "eng-T1-001".into(),
            domain: Domain::Engineering,
            test_group: TestGroup::T1,
            turns: vec![
                Turn {
                    turn_idx: 0,
                    role: Role::User,
                    content: "订单服务最近接口偶发 502。".into(),
                },
                Turn {
                    turn_idx: 1,
                    role: Role::User,
                    content: "先看看监控。".into(),
                },
            ],
            probe: Probe {
                at_turn: 2,
                query: "为什么会 502？".into(),
                expected_recall: vec![Expectation {
                    source_turn: 0,
                    evidence: "接口偶发 502".into(),
                    reason: "问题现象".into(),
                }],
                expected_not_recall: vec![],
            },
            expected_chunks: vec![crate::schema::ChunkExpectation {
                source_turn: 0,
                should_split_into: 1,
                boundary_hint: "单句".into(),
            }],
            key_words: vec!["502".into()],
            scenario: "bug-report".into(),
        }
    }

    #[test]
    fn clean_corpus_has_no_issues() {
        assert!(validate_one(&base()).is_empty(), "{:?}", validate_one(&base()));
    }

    #[test]
    fn detects_wrong_id_prefix() {
        let mut c = base();
        c.corpus_id = "xxx-T1-001".into();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn detects_at_turn_overflow() {
        let mut c = base();
        c.probe.at_turn = 99;
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn detects_out_of_range_source_turn() {
        let mut c = base();
        c.probe.expected_recall[0].source_turn = 5;
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Reference));
    }

    #[test]
    fn detects_fabricated_evidence() {
        let mut c = base();
        c.probe.expected_recall[0].evidence = "接口稳定在 99.9%".into();
        let issues = validate_one(&c);
        assert!(
            issues.iter().any(|i| i.level == Level::Evidence),
            "编造的 evidence 应被 L3 抓住"
        );
    }

    #[test]
    fn evidence_whitespace_insensitive() {
        let mut c = base();
        c.turns[0].content = "订单服务最近接口\n偶发 502。".into();
        c.probe.expected_recall[0].evidence = "接口 偶发 502".into();
        assert!(validate_one(&c).is_empty(), "{:?}", validate_one(&c));
    }

    #[test]
    fn detects_empty_recall() {
        let mut c = base();
        c.probe.expected_recall.clear();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn t1_requires_chunks() {
        let mut c = base();
        c.expected_chunks.clear();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn non_t1_rejects_chunks() {
        let mut c = base();
        c.test_group = TestGroup::T2;
        c.corpus_id = "eng-T2-001".into();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn t3_requires_anaphora() {
        let mut c = base();
        c.test_group = TestGroup::T3;
        c.corpus_id = "eng-T3-001".into();
        c.expected_chunks.clear();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn quota_detects_duplicate_id() {
        let a = base();
        let b = base();
        let issues = validate_quota(&[a, b]);
        assert!(issues.iter().any(|i| i.message.contains("重复")));
    }

    #[test]
    fn quota_detects_duplicate_query() {
        let mut a = base();
        a.corpus_id = "eng-T1-001".into();
        let mut b = base();
        b.corpus_id = "eng-T1-002".into();
        let issues = validate_quota(&[a, b]);
        assert!(issues.iter().any(|i| i.message.contains("相同 query")));
    }

    #[test]
    fn quota_detects_missing_domain_group() {
        let issues = validate_quota(&[base()]);
        // 只有 eng/T1 有，其余 35 个组合都缺
        assert!(issues.iter().filter(|i| i.message.contains("一条都没有")).count() >= 35);
    }

    // ---------- 补全：逐层逐判据的负向测试 ----------
    //
    // 每一层至少一个用例证明它真的能拦住错误。没有这些，
    // 「校验通过」只说明代码没 panic，不说明它真的在查。

    #[test]
    fn detects_non_contiguous_turn_idx() {
        let mut c = base();
        c.turns[1].turn_idx = 5;
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn detects_empty_content() {
        let mut c = base();
        c.turns[0].content = "   ".into();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn detects_empty_query() {
        let mut c = base();
        c.probe.query = " ".into();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Schema));
    }

    #[test]
    fn detects_empty_reason() {
        let mut c = base();
        c.probe.expected_recall[0].reason = "".into();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Reference));
    }

    #[test]
    fn detects_zero_split() {
        let mut c = base();
        c.expected_chunks[0].should_split_into = 0;
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Reference));
    }

    #[test]
    fn detects_empty_evidence() {
        let mut c = base();
        c.probe.expected_recall[0].evidence = " ".into();
        assert!(validate_one(&c).iter().any(|i| i.level == Level::Evidence));
    }

    #[test]
    fn detects_query_without_keyword() {
        let mut c = base();
        c.probe.query = "这个怎么处理？".into();
        assert!(
            validate_one(&c)
                .iter()
                .any(|i| i.level == Level::Evidence && i.message.contains("query 不含")),
            "query 与 evidence 零重叠时必须报"
        );
    }

    #[test]
    fn detects_evidence_without_keyword() {
        let mut c = base();
        // evidence 仍是子串（「接口偶发 502」在原文里），但不含核心实体词 `502`
        c.probe.expected_recall[0].evidence = "接口偶发".into();
        assert!(
            validate_one(&c)
                .iter()
                .any(|i| i.level == Level::Evidence && i.message.contains("evidence 不含")),
            "evidence 不含核心实体词时必须报"
        );
    }

    #[test]
    fn quota_detects_single_scenario() {
        let mut a = base();
        a.corpus_id = "eng-T1-001".into();
        a.probe.query = "q1 502".into();
        a.scenario = "bug-report".into();
        let mut b = base();
        b.corpus_id = "eng-T1-002".into();
        b.probe.query = "q2 502".into();
        b.scenario = "bug-report".into();
        let issues = validate_quota(&[a, b]);
        assert!(
            issues.iter().any(|i| i.message.contains("同一个场景")),
            "同组全部同场景时必须报"
        );
    }

    #[test]
    fn quota_allows_two_scenarios() {
        let mut a = base();
        a.corpus_id = "eng-T1-001".into();
        a.probe.query = "q1 502".into();
        a.scenario = "bug-report".into();
        let mut b = base();
        b.corpus_id = "eng-T1-002".into();
        b.probe.query = "q2 502".into();
        b.scenario = "api-design".into();
        let issues = validate_quota(&[a, b]);
        assert!(!issues.iter().any(|i| i.message.contains("同一个场景")));
    }

    #[test]
    fn quota_skips_scenario_check_when_empty() {
        // 旧语料没有 scenario 字段，不应因此报错
        let mut a = base();
        a.corpus_id = "eng-T1-001".into();
        a.probe.query = "q1 502".into();
        a.scenario = String::new();
        let mut b = base();
        b.corpus_id = "eng-T1-002".into();
        b.probe.query = "q2 502".into();
        b.scenario = String::new();
        let issues = validate_quota(&[a, b]);
        assert!(!issues.iter().any(|i| i.message.contains("同一个场景")));
    }
}
