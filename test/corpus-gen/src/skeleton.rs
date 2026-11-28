//! 骨架实例化：把 [`Plan`] + [`Scenario`] 渲染成具体文本。
//!
//! 关键设计：每个单元渲染后立即记录它在所在 turn `content` 里的**字节范围**，
//! `evidence` 直接按范围截取。这样「evidence 是 content 子串」这条硬约束
//! 在构造阶段就成立，`validate` 层只是复核，不是补救。
//!
//! 随机性用固定种子的 xorshift，种子由 `corpus_id` 派生——
//! 同一条语料每次生成结果完全一致，可复现。

use crate::longtext;
use crate::recipe::{ChunkSpec, Plan, TurnSpec, UnitRef};
use crate::scenario::{self, Scenario, UnitRole, slot_values};
use crate::schema::{Domain, TestGroup};
use std::collections::HashMap;
use std::ops::Range;

/// 确定性伪随机数（xorshift64*）。
///
/// 不用外部 crate：需求只是「同种子同序列」，标准库没有，
/// 自己写 20 行比引入 `rand` + `rand_chacha` 更划算。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        // 0 是 xorshift 的不动点，替换成非零常量
        Self(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        // 空切片在调用前已由 `slots_in` 校验，这里防御性返回首元素
        &xs[(self.next_u64() % xs.len() as u64) as usize]
    }
}

/// 由字符串派生种子（FNV-1a）。
fn seed_of(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// 渲染后的一个单元。
#[derive(Debug, Clone)]
pub struct RenderedUnit {
    pub role: UnitRole,
    pub text: String,
    /// 在所在 turn `content` 里的字节范围
    pub range: Range<usize>,
}

/// 渲染后的一个 turn。
#[derive(Debug, Clone)]
pub struct RenderedTurn {
    pub units: Vec<RenderedUnit>,
    pub content: String,
}

/// 骨架：结构已定，文本已渲染，但尚未序列化成 `Corpus`。
#[derive(Debug, Clone)]
pub struct Skeleton {
    pub corpus_id: String,
    pub domain: Domain,
    pub group: TestGroup,
    pub turns: Vec<RenderedTurn>,
    pub at_turn: usize,
    pub query: String,
    pub recall: Vec<UnitRef>,
    pub not_recall: Vec<UnitRef>,
    pub chunks: Vec<ChunkSpec>,
    /// 干扰场景的领域（T4/T6 有，其他组为 `None`）
    pub foreign_domain: Option<Domain>,
    /// 场景核心实体词（已渲染），用于裁剪 evidence 与校验可定位性
    pub key_words: Vec<String>,
    /// 主场景名（`Scenario.name`），用于 L6 多样性校验
    pub scenario: String,
}

impl Skeleton {
    /// 取某单元的文本（越界返回空串，由 validate 报错）。
    pub fn unit_text(&self, r: UnitRef) -> &str {
        self.turns
            .get(r.turn)
            .and_then(|t| t.units.get(r.unit))
            .map(|u| u.text.as_str())
            .unwrap_or("")
    }
}

/// 抽取模板里的槽位名。
fn slots_in(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                out.push(&after[..j]);
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out
}

/// 为一批模板选定槽位值（同一场景内同一槽位只选一次）。
fn resolve_slots<'a>(
    domain: Domain,
    templates: impl Iterator<Item = &'a str>,
    rng: &mut Rng,
) -> HashMap<&'a str, &'static str> {
    let mut map: HashMap<&'a str, &'static str> = HashMap::new();
    for t in templates {
        for slot in slots_in(t) {
            if map.contains_key(slot) {
                continue;
            }
            let pool = slot_values(domain, slot);
            if !pool.is_empty() {
                // `pick` 返回 `&&'static str`，解引用后才是 `&'static str`
                map.insert(slot, *rng.pick(pool));
            }
        }
    }
    map
}

/// 用已选定的槽位值替换 `{slot}`。
fn fill(template: &str, values: &HashMap<&str, &'static str>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                let name = &after[..j];
                match values.get(name) {
                    Some(v) => out.push_str(v),
                    // 未解析的槽位保留原样，validate 的 L1 会报错
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// 按「下一个单元的角色」选衔接词。
///
/// 不是所有单元都需要衔接：
/// - `Background` / `Detail` 自带叙述开头（「我查了监控」「舌淡苔白」），强加连接词反而怪
/// - `Distractor` 自己带「对了」「另外」这类词
/// - `Correction` 是「刚才那条不算」，自带转折
///
/// 只有 `Constraint` 和 `Conclusion` 是「接在别的话后面说的」，需要衔接。
/// 连接词必须比单元自身开头更轻，否则会重复（如「还有个要求：有个硬要求：」）。
fn connectors_for(role: UnitRole) -> &'static [&'static str] {
    match role {
        UnitRole::Constraint => &["另外", "不过"],
        UnitRole::Conclusion => &["所以", "看来"],
        _ => &[],
    }
}

/// 已自带衔接词的单元不再注入，否则会变成「而且顺便说一下」。
///
/// 只列真正的**衔接词**，不列口语填充词（「这个」「就是说」）：
/// 后者出现在句首很常见，但不是连接，不应该阻止注入。
const LEADING_CONNECTORS: &[&str] = &[
    "顺便", "另外", "对了", "不过", "而且", "然后", "其实", "还有", "所以", "看来",
];

fn has_leading_connector(text: &str) -> bool {
    LEADING_CONNECTORS.iter().any(|p| text.starts_with(p))
}

/// 按前后文确定性选衔接词（同 `corpus_id` 可复现）。
fn pick_connector(prev: &str, next: &str, candidates: &'static [&'static str]) -> &'static str {
    debug_assert!(!candidates.is_empty());
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in prev.bytes().chain(next.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    candidates[(h % candidates.len() as u64) as usize]
}

/// 把一组单元渲染成 turn。
///
/// 部分单元前插入口语衔接词（见 [`connectors_for`]），模拟真实对话的连贯性。
/// **衔接词不在任何 `range` 内**，所以 `evidence` 截取不受影响。
fn render_turn(units: Vec<(UnitRole, String)>) -> RenderedTurn {
    let mut content = String::new();
    let mut rendered = Vec::with_capacity(units.len());
    for (i, (role, text)) in units.iter().enumerate() {
        if i > 0 && !has_leading_connector(text) {
            let cands = connectors_for(*role);
            if !cands.is_empty() {
                content.push_str(pick_connector(&content, text, cands));
            }
        }
        let start = content.len();
        content.push_str(text);
        rendered.push(RenderedUnit {
            role: *role,
            text: text.clone(),
            range: start..content.len(),
        });
    }
    RenderedTurn {
        units: rendered,
        content,
    }
}

/// 实例化：`Plan` + 主场景 + 干扰场景 → `Skeleton`。
///
/// `foreign` 由调用方按 `plan` 里是否含 `TurnSpec::Foreign` 决定；
/// 缺省时 `skeleton` 会把 Foreign turn 渲染成空串，`validate` 会报错。
pub fn instantiate(
    corpus_id: &str,
    main: &Scenario,
    foreign: Option<&Scenario>,
    plan: &Plan,
) -> Skeleton {
    let mut rng = Rng::new(seed_of(corpus_id));

    // 主场景所有模板里的槽位，一次性选定
    let main_templates = main
        .units
        .iter()
        .map(|u| u.text)
        .chain(std::iter::once(main.query));
    let main_values = resolve_slots(main.domain, main_templates, &mut rng);

    // 干扰场景单独一套槽位，避免与主场景混用
    let foreign_values = foreign.map(|f| {
        let t = f.units.iter().map(|u| u.text).chain(std::iter::once(f.query));
        resolve_slots(f.domain, t, &mut rng)
    });

    let mut turns = Vec::with_capacity(plan.turns.len());
    for spec in &plan.turns {
        let units: Vec<(UnitRole, String)> = match spec {
            TurnSpec::Units(roles) => roles
                .iter()
                .filter_map(|&r| {
                    main.units
                        .iter()
                        .find(|u| u.role == r)
                        .map(|u| (r, fill(u.text, &main_values)))
                })
                .collect(),
            TurnSpec::Foreign(roles) => {
                let f = foreign;
                let vals = foreign_values.as_ref();
                match (f, vals) {
                    (Some(f), Some(vals)) => roles
                        .iter()
                        .filter_map(|&r| {
                            f.units
                                .iter()
                                .find(|u| u.role == r)
                                .map(|u| (r, fill(u.text, vals)))
                        })
                        .collect(),
                    _ => vec![],
                }
            }
            TurnSpec::LongText => longtext::long_text_of(main.domain)
                .map(|lt| vec![(UnitRole::Detail, lt.render())])
                .unwrap_or_default(),
            TurnSpec::Negate(idx) => {
                // 否定前一轮：引用它的前 24 个字符，保证指代明确
                let prev = turns
                    .get(*idx)
                    .map(|t: &RenderedTurn| t.content.chars().take(24).collect::<String>())
                    .unwrap_or_default();
                vec![(
                    UnitRole::Correction,
                    format!("刚才说的「{prev}」那条不算了，那个要求作废，按新的来。"),
                )]
            }
        };
        turns.push(render_turn(units));
    }

    // 查询：T3 用指代版，其余用场景 query
    //
    // T3 的指代词必须落在**场景自己的**核心实体词上，
    // 不能硬编码 `{symptom}`：legal / finance 场景没有这个槽位，
    // 会渲染成「刚才说的那个那个问题」。
    let query = match plan.group {
        TestGroup::T3 => {
            let kw = main
                .key_words
                .first()
                .map(|k| fill(k, &main_values))
                .unwrap_or_default();
            if kw.is_empty() {
                "刚才说的那件事，你还记得具体是什么吗？".to_string()
            } else {
                format!("刚才说的那个{kw}，你还记得具体是什么情况吗？")
            }
        }
        _ => fill(main.query, &main_values),
    };

    // T2 的 `expected_recall` 指向长文本 turn，而长文本不是主场景的模板文本。
    // 所以核心实体词要换成「长文本 key 的前缀」：
    // `longtext::tests::key_is_prefix_of_render` 保证 key 是渲染结果的前缀，
    // 截前 12 字符一定能在 evidence 里找到。
    let mut key_words: Vec<String> = main
        .key_words
        .iter()
        .map(|k| fill(k, &main_values))
        .collect();
    if plan.turns.iter().any(|t| matches!(t, TurnSpec::LongText))
        && let Some(lt) = longtext::long_text_of(main.domain)
    {
        key_words = vec![lt.key.chars().take(12).collect()];
    }

    // `ChunkSpec.count` 不能直接用配方里的值：配方假设某个 turn 有 N 个单元，
    // 但场景未必提供了全部角色（如 `theory` 没有 `Constraint`）。
    // 按实际渲染出的单元数覆盖，否则「3 块 × 平均 14 字符」这种误报会持续。
    let chunks: Vec<ChunkSpec> = plan
        .chunks
        .iter()
        .map(|c| ChunkSpec {
            turn: c.turn,
            count: turns.get(c.turn).map(|t| t.units.len()).unwrap_or(c.count),
            hint: c.hint,
        })
        .collect();

    Skeleton {
        corpus_id: corpus_id.to_string(),
        domain: main.domain,
        group: plan.group,
        turns,
        at_turn: plan.at_turn,
        query,
        recall: plan.recall.clone(),
        not_recall: plan.not_recall.clone(),
        chunks,
        foreign_domain: foreign.map(|f| f.domain),
        key_words,
        scenario: main.name.to_string(),
    }
}

/// 为主场景挑一个干扰场景：优先同领域另一个场景，T6 优先不同领域。
pub fn pick_foreign(
    main: &Scenario,
    group: TestGroup,
    rng_seed: u64,
) -> Option<&Scenario> {
    let mut rng = Rng::new(rng_seed);
    let candidates: Vec<&Scenario> = if group == TestGroup::T6 {
        scenario::SCENARIOS
            .iter()
            .filter(|s| s.domain != main.domain)
            .collect()
    } else {
        scenario::scenarios_of(main.domain)
            .filter(|s| s.name != main.name)
            .collect()
    };
    if candidates.is_empty() {
        return None;
    }
    Some(*rng.pick(&candidates))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipe::plan_for;

    fn first_scenario(d: Domain) -> &'static Scenario {
        scenario::scenarios_of(d).next().unwrap()
    }

    #[test]
    fn seed_is_stable() {
        assert_eq!(seed_of("eng-T1-001"), seed_of("eng-T1-001"));
        assert_ne!(seed_of("eng-T1-001"), seed_of("eng-T1-002"));
    }

    #[test]
    fn rng_zero_seed_does_not_stick() {
        let mut r = Rng::new(0);
        let a = r.next_u64();
        let b = r.next_u64();
        assert_ne!(a, b);
    }

    #[test]
    fn fill_replaces_known_slots() {
        let mut m = HashMap::new();
        m.insert("x", "X");
        assert_eq!(fill("a{x}b", &m), "aXb");
    }

    #[test]
    fn fill_leaves_unknown_slot() {
        let m = HashMap::new();
        assert_eq!(fill("a{x}b", &m), "a{x}b");
    }

    #[test]
    fn fill_handles_unclosed_brace() {
        let m = HashMap::new();
        assert_eq!(fill("a{b", &m), "a{b");
    }

    /// 每个组 × 每个领域都能实例化，且没有残留 `{slot}`。
    #[test]
    fn instantiate_all_groups_all_domains() {
        for d in Domain::ALL {
            let main = first_scenario(d);
            for g in TestGroup::ALL {
                let plan = plan_for(g);
                let foreign = if plan
                    .turns
                    .iter()
                    .any(|t| matches!(t, TurnSpec::Foreign(_)))
                {
                    pick_foreign(main, g, 42)
                } else {
                    None
                };
                let id = format!("{}-{}-001", d.prefix(), g.as_str());
                let sk = instantiate(&id, main, foreign, &plan);
                for (i, t) in sk.turns.iter().enumerate() {
                    assert!(
                        !t.content.contains('{'),
                        "{id} turn {i} 残留未解析槽位: {}",
                        t.content
                    );
                }
                assert!(!sk.query.contains('{'), "{id} query 残留未解析槽位");
            }
        }
    }

    /// 单元 range 必须能精确切回原文。
    #[test]
    fn unit_ranges_are_exact() {
        let main = first_scenario(Domain::Engineering);
        let plan = plan_for(TestGroup::T1);
        let sk = instantiate("eng-T1-001", main, None, &plan);
        for t in &sk.turns {
            for u in &t.units {
                assert_eq!(
                    &t.content[u.range.clone()],
                    u.text.as_str(),
                    "range 与实际文本不一致"
                );
            }
        }
    }

    /// 同一条语料两次实例化必须完全一致（可复现）。
    #[test]
    fn deterministic() {
        let main = first_scenario(Domain::Medical);
        let plan = plan_for(TestGroup::T2);
        let a = instantiate("med-T2-001", main, None, &plan);
        let b = instantiate("med-T2-001", main, None, &plan);
        assert_eq!(a.query, b.query);
        for (x, y) in a.turns.iter().zip(&b.turns) {
            assert_eq!(x.content, y.content);
        }
    }

    /// 不同 corpus_id 应产生不同措辞（至少 query 或某个 turn 不同）。
    #[test]
    fn different_ids_differ() {
        let main = first_scenario(Domain::Finance);
        let plan = plan_for(TestGroup::T1);
        let a = instantiate("fin-T1-001", main, None, &plan);
        let b = instantiate("fin-T1-002", main, None, &plan);
        let same = a.query == b.query
            && a.turns
                .iter()
                .zip(&b.turns)
                .all(|(x, y)| x.content == y.content);
        assert!(!same, "不同 corpus_id 生成了完全相同的语料");
    }

    /// T3 的 query 必须含指代词。
    #[test]
    fn t3_query_has_anaphora() {
        let main = first_scenario(Domain::Engineering);
        let plan = plan_for(TestGroup::T3);
        let sk = instantiate("eng-T3-001", main, None, &plan);
        assert!(
            sk.query.contains("那个"),
            "T3 query 缺指代词: {}",
            sk.query
        );
    }

    /// T5 的 Negate turn 必须引用前文。
    #[test]
    fn t5_negate_references_previous() {
        let main = first_scenario(Domain::Legal);
        let plan = plan_for(TestGroup::T5);
        let sk = instantiate("law-T5-001", main, None, &plan);
        let negate = sk.turns.iter().find(|t| {
            t.units
                .iter()
                .any(|u| u.role == UnitRole::Correction)
        });
        let negate = negate.expect("T5 缺 Correction turn");
        assert!(negate.content.contains("不算了"), "Negate 文本异常");
    }

    /// T2 的长文本必须 ≥500 字符。
    #[test]
    fn t2_long_text_is_long() {
        for d in Domain::ALL {
            let main = first_scenario(d);
            let plan = plan_for(TestGroup::T2);
            let id = format!("{}-T2-001", d.prefix());
            let sk = instantiate(&id, main, None, &plan);
            let long = sk
                .turns
                .iter()
                .max_by_key(|t| t.content.len())
                .unwrap();
            assert!(
                long.content.chars().count() >= 500,
                "{d} 的 T2 长文本只有 {} 字符",
                long.content.chars().count()
            );
        }
    }

    /// T6 的干扰场景必须来自不同领域。
    #[test]
    fn t6_foreign_is_other_domain() {
        for d in Domain::ALL {
            let main = first_scenario(d);
            let f = pick_foreign(main, TestGroup::T6, 7).expect("T6 缺干扰场景");
            assert_ne!(f.domain, main.domain, "T6 干扰场景领域相同");
        }
    }

    /// T4 的干扰场景必须同领域但不同场景。
    #[test]
    fn t4_foreign_is_other_scenario_same_domain() {
        for d in Domain::ALL {
            let main = first_scenario(d);
            let f = pick_foreign(main, TestGroup::T4, 7).expect("T4 缺干扰场景");
            assert_eq!(f.domain, main.domain);
            assert_ne!(f.name, main.name);
        }
    }
}
