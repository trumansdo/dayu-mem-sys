//! 语料 schema：结构定义与枚举。
//!
//! 所有字段的语义与约束见 `docs/19-测试语料生成方案.md` 第五节。
//! 校验逻辑在 [`crate::validate`]，本模块只负责结构。

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// 一条完整语料。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Corpus {
    /// 唯一标识，格式 `{domain}-{group}-{seq}`，如 `eng-T3-001`
    pub corpus_id: String,
    pub domain: Domain,
    pub test_group: TestGroup,
    pub turns: Vec<Turn>,
    pub probe: Probe,
    /// 分块期望；只有 T1 组必须有
    #[serde(default)]
    pub expected_chunks: Vec<ChunkExpectation>,
    /// 场景核心实体词（已渲染）。用于校验 `query` 能定位到 `evidence`。
    #[serde(default)]
    pub key_words: Vec<String>,
    /// 生成时用的场景名（如 `bug-report`）。
    ///
    /// 用于 L6 多样性校验：同一 (领域, 组) 内不应全部来自同一个场景，
    /// 否则 6 条语料只是同一个模板的 6 次填槽，测不出泛化能力。
    #[serde(default)]
    pub scenario: String,
}

/// 领域。六个领域覆盖「同一个人跨领域记忆」的场景（对应 T6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    Engineering,
    Medical,
    Legal,
    Finance,
    Daily,
    Science,
}

impl Domain {
    /// 全部领域，顺序与配额表一致。
    pub const ALL: [Domain; 6] = [
        Domain::Engineering,
        Domain::Medical,
        Domain::Legal,
        Domain::Finance,
        Domain::Daily,
        Domain::Science,
    ];

    /// `corpus_id` 里用的三字母前缀。
    pub fn prefix(self) -> &'static str {
        match self {
            Domain::Engineering => "eng",
            Domain::Medical => "med",
            Domain::Legal => "law",
            Domain::Finance => "fin",
            Domain::Daily => "dly",
            Domain::Science => "sci",
        }
    }
}

impl fmt::Display for Domain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Domain::Engineering => "engineering",
            Domain::Medical => "medical",
            Domain::Legal => "legal",
            Domain::Finance => "finance",
            Domain::Daily => "daily",
            Domain::Science => "science",
        };
        f.write_str(s)
    }
}

impl FromStr for Domain {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "engineering" => Ok(Domain::Engineering),
            "medical" => Ok(Domain::Medical),
            "legal" => Ok(Domain::Legal),
            "finance" => Ok(Domain::Finance),
            "daily" => Ok(Domain::Daily),
            "science" => Ok(Domain::Science),
            other => Err(format!(
                "未知领域 `{other}`，可选：engineering / medical / legal / finance / daily / science"
            )),
        }
    }
}

/// 测试组。每组对应一个真实失效模式，见 `docs/19` 第六节。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TestGroup {
    /// 分块粒度：一个 turn 含多个语义单元
    T1,
    /// 长短文本：长文本细节能否被短 query 召回
    T2,
    /// 指代回指：「那个/上次/第 N 条」
    T3,
    /// 话题动态：A → B → A
    T4,
    /// 纠正时效：被否定的内容不再召回
    T5,
    /// 领域区分：跨领域共存时只召回同领域
    T6,
}

impl TestGroup {
    pub const ALL: [TestGroup; 6] = [
        TestGroup::T1,
        TestGroup::T2,
        TestGroup::T3,
        TestGroup::T4,
        TestGroup::T5,
        TestGroup::T6,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            TestGroup::T1 => "T1",
            TestGroup::T2 => "T2",
            TestGroup::T3 => "T3",
            TestGroup::T4 => "T4",
            TestGroup::T5 => "T5",
            TestGroup::T6 => "T6",
        }
    }
}

impl fmt::Display for TestGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TestGroup {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "T1" | "t1" => Ok(TestGroup::T1),
            "T2" | "t2" => Ok(TestGroup::T2),
            "T3" | "t3" => Ok(TestGroup::T3),
            "T4" | "t4" => Ok(TestGroup::T4),
            "T5" | "t5" => Ok(TestGroup::T5),
            "T6" | "t6" => Ok(TestGroup::T6),
            other => Err(format!("未知测试组 `{other}`，可选：T1–T6")),
        }
    }
}

/// 一轮对话。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    /// 从 0 连续递增
    pub turn_idx: usize,
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// 探针：在第 `at_turn` 轮发起查询。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Probe {
    pub at_turn: usize,
    pub query: String,
    #[serde(default)]
    pub expected_recall: Vec<Expectation>,
    #[serde(default)]
    pub expected_not_recall: Vec<Expectation>,
}

/// 一条期望（召回或不召回）。
///
/// `evidence` 必须是 `turns[source_turn].content` 的子串——这是
/// 防编造证据的硬约束，在 `validate::check_evidence` 里强制。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Expectation {
    pub source_turn: usize,
    pub evidence: String,
    pub reason: String,
}

/// 分块期望。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkExpectation {
    pub source_turn: usize,
    pub should_split_into: usize,
    #[serde(default)]
    pub boundary_hint: String,
}

impl Corpus {
    /// 探针可见的 turn（`turn_idx < at_turn`）。
    pub fn visible_turns(&self) -> &[Turn] {
        let n = self.probe.at_turn.min(self.turns.len());
        &self.turns[..n]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_roundtrip() {
        for d in Domain::ALL {
            assert_eq!(d.to_string().parse::<Domain>().unwrap(), d);
        }
    }

    #[test]
    fn test_group_roundtrip() {
        for g in TestGroup::ALL {
            assert_eq!(g.as_str().parse::<TestGroup>().unwrap(), g);
        }
    }

    #[test]
    fn domain_prefix_unique() {
        let mut seen = std::collections::HashSet::new();
        for d in Domain::ALL {
            assert!(seen.insert(d.prefix()), "前缀重复: {}", d.prefix());
        }
    }

    #[test]
    fn visible_turns_respects_at_turn() {
        let c = Corpus {
            corpus_id: "eng-T1-001".into(),
            domain: Domain::Engineering,
            test_group: TestGroup::T1,
            turns: (0..5)
                .map(|i| Turn {
                    turn_idx: i,
                    role: Role::User,
                    content: format!("t{i}"),
                })
                .collect(),
            probe: Probe {
                at_turn: 3,
                query: "q".into(),
                expected_recall: vec![],
                expected_not_recall: vec![],
            },
            expected_chunks: vec![],
            key_words: vec![],
            scenario: String::new(),
        };
        assert_eq!(c.visible_turns().len(), 3);
    }

    #[test]
    fn visible_turns_clamps_overflow() {
        let mut c = Corpus {
            corpus_id: "eng-T1-001".into(),
            domain: Domain::Engineering,
            test_group: TestGroup::T1,
            turns: vec![Turn {
                turn_idx: 0,
                role: Role::User,
                content: "x".into(),
            }],
            probe: Probe {
                at_turn: 99,
                query: "q".into(),
                expected_recall: vec![],
                expected_not_recall: vec![],
            },
            expected_chunks: vec![],
            key_words: vec![],
            scenario: String::new(),
        };
        assert_eq!(c.visible_turns().len(), 1);
        c.probe.at_turn = 0;
        assert!(c.visible_turns().is_empty());
    }
}
