//! 六组配方：把场景素材按不同结构组装成对话，并给出探针与期望。
//!
//! 设计原则：**配方只描述结构，不描述内容。**
//! 六组共用同一批场景素材，差异全部落在「单元如何组合成 turn」
//! 和「探针问什么」，这样组间差异可归因到结构。
//!
//! 每个配方产出一个 [`Plan`]，由 [`crate::skeleton`] 实例化为具体文本。

use crate::scenario::UnitRole;
use crate::schema::TestGroup;

/// 一个 turn 的构造方式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnSpec {
    /// 用主场景里指定角色的单元，按给定顺序拼接。
    Units(Vec<UnitRole>),
    /// 用**干扰场景**里指定角色的单元（T4 话题切换、T6 跨领域）。
    Foreign(Vec<UnitRole>),
    /// 用该领域的长文本（T2）。
    LongText,
    /// 用「否定前文」的模板（T5），参数是被否定的 turn 序号。
    Negate(usize),
}

/// 期望项的定位：第 `turn` 个 turn 里的第 `unit` 个单元。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UnitRef {
    pub turn: usize,
    pub unit: usize,
}

impl UnitRef {
    const fn new(turn: usize, unit: usize) -> Self {
        Self { turn, unit }
    }
}

/// 分块期望。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkSpec {
    pub turn: usize,
    pub count: usize,
    pub hint: &'static str,
}

/// 一个完整的生成计划。
#[derive(Debug, Clone)]
pub struct Plan {
    pub group: TestGroup,
    pub turns: Vec<TurnSpec>,
    /// 探针在第几轮（0-based，必须 < turns.len()）
    pub at_turn: usize,
    /// 探针查询模板（`{slot}` 由主场景填充）
    pub query: &'static str,
    pub recall: Vec<UnitRef>,
    pub not_recall: Vec<UnitRef>,
    pub chunks: Vec<ChunkSpec>,
}

/// 取某测试组的配方。
pub fn plan_for(group: TestGroup) -> Plan {
    match group {
        TestGroup::T1 => t1_chunking(),
        TestGroup::T2 => t2_long_text(),
        TestGroup::T3 => t3_anaphora(),
        TestGroup::T4 => t4_topic_switch(),
        TestGroup::T5 => t5_correction(),
        TestGroup::T6 => t6_domain_isolation(),
    }
}

/// T1 分块粒度：一个 turn 里塞三个语义单元，期望切成三块。
fn t1_chunking() -> Plan {
    Plan {
        group: TestGroup::T1,
        turns: vec![
            TurnSpec::Units(vec![
                UnitRole::Background,
                UnitRole::Constraint,
                UnitRole::Detail,
            ]),
            // turn 1 放「结论 + 干扰项」：结论是答案，不该进 `not_recall`；
            // 真正该被排除的是同轮里的干扰项。
            TurnSpec::Units(vec![UnitRole::Conclusion, UnitRole::Distractor]),
        ],
        at_turn: 2,
        query: "",
        recall: vec![UnitRef::new(0, 0)],
        not_recall: vec![UnitRef::new(1, 1)],
        chunks: vec![ChunkSpec {
            turn: 0,
            count: 3,
            hint: "背景 / 约束 / 细节是三个独立语义单元",
        }],
    }
}

/// T2 长短文本：一段 500+ 字的长文本，query 只问其中一个细节。
fn t2_long_text() -> Plan {
    Plan {
        group: TestGroup::T2,
        turns: vec![
            TurnSpec::Units(vec![UnitRole::Background]),
            TurnSpec::LongText,
            TurnSpec::Units(vec![UnitRole::Conclusion]),
        ],
        at_turn: 3,
        query: "",
        recall: vec![UnitRef::new(1, 0)],
        not_recall: vec![UnitRef::new(2, 0)],
        chunks: vec![],
    }
}

/// T3 指代回指：先给实体，后文用「那个」指代。
/// T3 指代回指：前几轮建立具体实体，最后用「那个」指代。
///
/// 只用所有场景都有的角色（`Background` / `Detail` / `Conclusion` / `Distractor`）：
/// legal 与 finance 的场景没有 `Constraint`，配方若引用它，
/// `filter_map` 会静默生成空 turn。
fn t3_anaphora() -> Plan {
    Plan {
        group: TestGroup::T3,
        turns: vec![
            TurnSpec::Units(vec![UnitRole::Background, UnitRole::Detail]),
            TurnSpec::Units(vec![UnitRole::Conclusion]),
            TurnSpec::Units(vec![UnitRole::Distractor]),
        ],
        at_turn: 3,
        query: "",
        recall: vec![UnitRef::new(0, 0)],
        not_recall: vec![],
        chunks: vec![],
    }
}

/// T4 话题动态：A → B → 回到 A。
///
/// turn 0/1 是话题 A，turn 2 是干扰场景的话题 B，turn 3 回到 A。
fn t4_topic_switch() -> Plan {
    Plan {
        group: TestGroup::T4,
        turns: vec![
            TurnSpec::Units(vec![UnitRole::Background]),
            TurnSpec::Units(vec![UnitRole::Detail]),
            TurnSpec::Foreign(vec![UnitRole::Background, UnitRole::Detail]),
            TurnSpec::Units(vec![UnitRole::Conclusion]),
        ],
        at_turn: 4,
        query: "",
        recall: vec![UnitRef::new(0, 0)],
        not_recall: vec![UnitRef::new(2, 0), UnitRef::new(2, 1)],
        chunks: vec![],
    }
}

/// T5 纠正时效：先给约束，再显式否定，问的是否定后的结论。
fn t5_correction() -> Plan {
    Plan {
        group: TestGroup::T5,
        turns: vec![
            TurnSpec::Units(vec![UnitRole::Background]),
            // 用 `Detail` 而非 `Constraint`：legal / finance 的场景没有 Constraint，
            // 引用它会让 `filter_map` 静默生成空 turn。
            TurnSpec::Units(vec![UnitRole::Detail]),
            TurnSpec::Negate(1),
            TurnSpec::Units(vec![UnitRole::Conclusion]),
        ],
        at_turn: 4,
        query: "",
        // 指向现象描述（turn 0）：query 问的是「为什么会出现这个现象」，
        // 召回目标就该是现象本身。Conclusion 的措辞是「初步判断是 X 的配置……」
        // 不含核心实体词，指向它会让可定位性校验失败。
        recall: vec![UnitRef::new(0, 0)],
        not_recall: vec![UnitRef::new(1, 0)],
        chunks: vec![],
    }
}

/// T6 领域区分：同领域两个高强度球，另一个领域一段完整话题。
fn t6_domain_isolation() -> Plan {
    Plan {
        group: TestGroup::T6,
        turns: vec![
            TurnSpec::Units(vec![UnitRole::Background, UnitRole::Constraint]),
            TurnSpec::Foreign(vec![UnitRole::Background, UnitRole::Detail]),
            TurnSpec::Units(vec![UnitRole::Conclusion]),
        ],
        at_turn: 3,
        query: "",
        recall: vec![UnitRef::new(0, 0)],
        not_recall: vec![UnitRef::new(1, 0), UnitRef::new(1, 1)],
        chunks: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_group_has_plan() {
        for g in TestGroup::ALL {
            let p = plan_for(g);
            assert_eq!(p.group, g);
        }
    }

    /// `at_turn` 必须落在 `turns` 范围内，否则 `visible_turns` 会拿到空切片。
    #[test]
    fn at_turn_in_range() {
        for g in TestGroup::ALL {
            let p = plan_for(g);
            // `at_turn == turns.len()` 合法：所有轮说完之后再问
            assert!(
                p.at_turn <= p.turns.len(),
                "{g} 的 at_turn={} 超出 turns.len()={}",
                p.at_turn,
                p.turns.len()
            );
        }
    }

    /// 所有期望引用必须落在 `at_turn` 之前的 turn 里。
    ///
    /// `not_recall` 里的引用**允许**指向 `at_turn` 之前任意 turn——
    /// 它们恰恰是「在可见范围内但不该召回」的对照项。
    #[test]
    fn refs_point_to_visible_turns() {
        for g in TestGroup::ALL {
            let p = plan_for(g);
            for r in p.recall.iter().chain(&p.not_recall) {
                assert!(
                    r.turn < p.at_turn,
                    "{g} 的引用指向 turn {}，但 at_turn={}",
                    r.turn,
                    p.at_turn
                );
                assert!(
                    r.turn < p.turns.len(),
                    "{g} 的引用 turn {} 越界",
                    r.turn
                );
            }
        }
    }

    /// T1 必须有分块期望，其他组不该有。
    #[test]
    fn only_t1_has_chunk_expectation() {
        for g in TestGroup::ALL {
            let p = plan_for(g);
            if g == TestGroup::T1 {
                assert!(!p.chunks.is_empty(), "T1 缺分块期望");
            } else {
                assert!(p.chunks.is_empty(), "{g} 不该有分块期望");
            }
        }
    }

    /// T4/T6 必须有干扰场景，否则测不到「话题切换 / 跨领域」。
    #[test]
    fn t4_and_t6_use_foreign_scenario() {
        for g in [TestGroup::T4, TestGroup::T6] {
            let p = plan_for(g);
            assert!(
                p.turns.iter().any(|t| matches!(t, TurnSpec::Foreign(_))),
                "{g} 缺 Foreign turn"
            );
        }
    }

    /// T5 必须有否定 turn。
    #[test]
    fn t5_has_negate_turn() {
        let p = plan_for(TestGroup::T5);
        assert!(
            p.turns.iter().any(|t| matches!(t, TurnSpec::Negate(_))),
            "T5 缺 Negate turn"
        );
    }

    /// T2 必须有长文本 turn。
    #[test]
    fn t2_has_long_text_turn() {
        let p = plan_for(TestGroup::T2);
        assert!(
            p.turns.iter().any(|t| matches!(t, TurnSpec::LongText)),
            "T2 缺 LongText turn"
        );
    }

    /// 每个配方至少要有一条期望召回，否则测不出东西。
    #[test]
    fn every_plan_has_recall_expectation() {
        for g in TestGroup::ALL {
            let p = plan_for(g);
            assert!(!p.recall.is_empty(), "{g} 没有 expected_recall");
        }
    }
}
