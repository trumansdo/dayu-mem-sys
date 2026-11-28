//! 可控密度的合成语料
//!
//! 现有 `corpus` 的问题是「375 条基础句 × 不同前缀」——文本唯一但语义只有
//! 375 种。规模一上去，同一条记忆被复制几十份，强关联球里全是副本，
//! 测出来的覆盖率没有意义。
//!
//! 这里换一种构造：**话题簇**。
//!
//! ```text
//! 15 领域 × 4 子话题 = 60 个话题
//! 每个话题：5 个名词 × 6 动作 × 6 方案 × 6 效果 × 4 模板
//! ```
//!
//! 语义分层由「共享哪些词」决定：
//!
//! | 关系 | 共享 | 预期余弦 |
//! |:--|:--|:--|
//! | 同话题 | 5 个名词 + 动作/方案/效果池 | 0.55 – 0.85（强关联） |
//! | 同领域不同话题 | 领域前缀 + 句式 | 0.30 – 0.55（印象） |
//! | 跨领域 | 只有通用句式 | < 0.30（无关） |
//!
//! 于是「相关球密度」变成可算的：
//!
//! ```text
//! N 球，60 话题 → 每话题 N/60 条
//! 强关联 = N/60        （1.7% @ N=10000）
//! 印象   = N/15        （20%  @ N=10000）
//! ```
//!
//! 数据表在 `synth_data.rs`，由脚本从原 cjs 机械转换。

mod data {
    pub use crate::synth_data::*;
}

pub use data::{Pools, Topic, POOLS, TOPICS};

/// 一条合成记忆。`topic` 是话题 id，用于计算语义分层。
#[derive(Debug, Clone)]
pub struct Mem {
    pub text: String,
    pub domain: &'static str,
    pub topic: &'static str,
}

impl From<&Mem> for crate::dataset::Memory {
    fn from(m: &Mem) -> Self {
        Self {
            text: m.text.clone(),
            domain: m.domain.to_string(),
        }
    }
}

/// 批量转换：`Harness::seed_graph` 吃的是 `dataset::Memory`，
/// 而 synth 的 `Mem` 多带一个 `topic` 字段（语义分层用）。
/// 在边界处转换一次，比让两边共享一个带冗余字段的类型干净。
pub fn to_memories(mems: &[Mem]) -> Vec<crate::dataset::Memory> {
    mems.iter().map(Into::into).collect()
}

/// 一条合成查询
#[derive(Debug, Clone)]
pub struct SynthQuery {
    pub q: String,
    pub topic: &'static str,
    pub domain: &'static str,
    pub noun: &'static str,
}

/// 线性同余伪随机：同一个 seed 永远产生同一份语料
///
/// 不用 `rand` crate：语料必须**跨语言可复现**（原 cjs 用同一组常数），
/// 换 RNG 实现会让历史运行的语料对不上。
struct Rng(u32);

impl Rng {
    fn new(seed: u32) -> Self {
        Self(seed)
    }
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0 as f64 / 4_294_967_296.0
    }
    fn pick<'a, T>(&mut self, arr: &'a [T]) -> &'a T {
        &arr[(self.next_f64() * arr.len() as f64) as usize % arr.len()]
    }
}

/// 话题 id 的稳定散列，用来把领域词池切成两半
fn hash_code(s: &str) -> u32 {
    s.chars().fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32))
}

/// 按话题把领域词池切成两半，每半 3 个
///
/// 领域池直接给全部话题用时，同领域不同话题也共享动作/方案/效果，
/// 余弦能到 0.70——与同话题（0.78）几乎分不开。按奇偶切开后，
/// 同领域相邻话题的词池完全不重叠，同领域余弦降到「只靠领域前缀和句式」的 0.5 左右。
fn half_pool<'a>(arr: &'a [&'a str], topic_id: &str) -> Vec<&'a str> {
    let h = (hash_code(topic_id) % 2) as usize;
    let half: Vec<&str> = arr
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 2 == h)
        .map(|(_, s)| *s)
        .collect();
    if half.is_empty() {
        arr.to_vec()
    } else {
        half
    }
}

fn pools_of(domain: &str) -> &'static Pools {
    POOLS
        .iter()
        .find(|p| p.domain == domain)
        .unwrap_or_else(|| panic!("领域 `{domain}` 没有词池"))
}

/// 生成 `n` 条记忆
///
/// 分配方式：先按话题轮转（保证每个话题都有代表），再补足余数。
/// 这样任意 `n` 下每个话题的条数都接近 `n / 话题数`，密度可预测。
///
/// `topic_limit` 控制启用多少个话题（默认全用 60 个）：
/// - 60 个 → 强关联密度 1.67%（宽松）
/// - 20 个 → 强关联密度 5.0%（接近真实记忆系统）
/// - 12 个 → 8.3%（重度相关场景）
pub fn generate(n: usize, seed: u32, topic_limit: usize) -> Vec<Mem> {
    let all: Vec<&Topic> = TOPICS.iter().take(topic_limit.clamp(1, TOPICS.len())).collect();
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(n);

    for i in 0..n {
        let t = all[i % all.len()];
        let p = pools_of(t.domain);

        // 三个不同的同话题名词：共享的名词越多，同话题余弦越高，
        // 与「只共享句式」的同领域句子才拉得开
        let mut shuffled: Vec<&str> = t.nouns.to_vec();
        for k in (1..shuffled.len()).rev() {
            let j = (rng.next_f64() * (k + 1) as f64) as usize % (k + 1);
            shuffled.swap(k, j);
        }

        let actions = half_pool(p.actions, t.id);
        let plans = half_pool(p.plans, t.id);
        let effects = half_pool(p.effects, t.id);

        let action = rng.pick(&actions);
        let plan = rng.pick(&plans);
        let effect = rng.pick(&effects);
        let tpl = (rng.next_f64() * 4.0) as usize % 4;

        out.push(Mem {
            text: crate::synth_data::template(
                tpl,
                action,
                shuffled[0],
                shuffled[1],
                shuffled[2],
                plan,
                effect,
            ),
            domain: t.domain,
            topic: t.id,
        });
    }
    out
}

/// 生成查询：每个话题三条，问的是「这个话题下最典型的那件事」
///
/// 用名词 + 通用问法，不直接复述任何一条记忆的文本——
/// 否则测出来的是「字符串匹配」而不是「语义召回」。
pub fn queries(topic_limit: usize) -> Vec<SynthQuery> {
    let mut out = Vec::new();
    for t in TOPICS.iter().take(topic_limit.clamp(1, TOPICS.len())) {
        for k in 0..3usize {
            let noun = t.nouns[k % t.nouns.len()];
            let other = t.nouns[(k + 2) % t.nouns.len()];
            let q = match k {
                0 => format!("{noun}和{other}该怎么处理"),
                1 => format!("{noun}这块有什么坑"),
                _ => format!("{noun}和{other}的最佳做法是什么"),
            };
            out.push(SynthQuery {
                q,
                topic: t.id,
                domain: t.domain,
                noun,
            });
        }
    }
    out
}

/// 建管道：同话题内连成链，同领域跨话题连弱边
///
/// 返回 `(a, b, w)`，与 `corpus::build_edges` 同形，便于直接喂 `seed_graph`。
pub fn build_edges(mems: &[Mem]) -> crate::corpus::Edges {
    let mut by_topic: std::collections::HashMap<&str, Vec<usize>> = Default::default();
    let mut by_domain: std::collections::HashMap<&str, Vec<usize>> = Default::default();
    for (i, m) in mems.iter().enumerate() {
        by_topic.entry(m.topic).or_default().push(i);
        by_domain.entry(m.domain).or_default().push(i);
    }

    let mut a = Vec::new();
    let mut b = Vec::new();
    let mut w: Vec<f32> = Vec::new();

    // 同话题：每个球连前后各 2 个（环形），w 0.5~0.9
    for members in by_topic.values() {
        let m = members.len();
        if m < 2 {
            continue;
        }
        for j in 0..m {
            for step in [1usize, 2] {
                let x = members[j];
                let y = members[(j + step) % m];
                if x == y {
                    continue;
                }
                a.push(x);
                b.push(y);
                w.push(0.5 + ((j + step) % 5) as f32 * 0.1);
            }
        }
    }

    // 同领域跨话题：稀疏弱边，模拟「隐约的关联」
    for members in by_domain.values() {
        let n = members.len();
        for j in (0..n).step_by(17) {
            let x = members[j];
            let y = members[(j + 53) % n];
            if x == y {
                continue;
            }
            a.push(x);
            b.push(y);
            w.push(0.1 + (j % 3) as f32 * 0.05);
        }
    }

    crate::corpus::Edges { a, b, w }
}

/// 每个话题的期望条数（用于核对密度）
pub fn density(n: usize) -> serde_json::Value {
    let t = TOPICS.len();
    serde_json::json!({
        "topics": t,
        "perTopic": (n as f64 / t as f64 * 10.0).round() / 10.0,
        "strongRatio": (1.0 / t as f64 * 10000.0).round() / 10000.0,
        "impressionRatio": (1.0 / POOLS.len() as f64 * 10000.0).round() / 10000.0,
    })
}
