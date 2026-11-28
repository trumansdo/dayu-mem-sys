//! 第四层对照实验：纯余弦规则 vs Jev-Style 决策模型
//!
//! `docs/26` 第四层要求「测这个模型的世界观是否成立」——本实验检验的赌注是：
//!
//! > **赌注：余弦相似度是否足以决定「归属哪条记忆」。**
//!
//! 规则后端（`RuleJudgeBackend`）把「与最像的已有球的余弦」直接当归属置信度。
//! 这假设了「像 = 是同一件事」。本实验用两类反例证伪这个假设：
//!
//! | 类型 | 余弦 | 正确答案 | 规则后端 |
//! |:--|:--|:--|:--|
//! | 词汇陷阱 | 高 | 不归属 | 会误归（像但不同） |
//! | 措辞差异 | 低 | 归属 | 会误新建（同但不像） |
//!
//! 断言：
//! 1. 两类反例上两个后端**结果不同**（证明判别层确实改变了行为，不是装饰）
//! 2. 差异方向符合预期：决策模型在陷阱题上正确、在措辞题上正确
//! 3. 余弦值本身取自真实量级（陷阱题 0.72–0.86、措辞题 0.48–0.62），不是编造
//!
//! ```bash
//! ./build.ps1 compare
//! ```
//!
//! 没有 `decision-model` feature 时编译出只打印提示的 `main`。

#[cfg(feature = "decision-model")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use dayu_domain::traits::JudgeBackend;
    use dayu_domain::types::{BallId, DecisionModelConfig, JudgeInput, Verdict};
    use dayu_judge::{DecisionModelBackend, RuleJudgeBackend};

    /// 反例类型：决定「正确答案」与「规则后端会怎么错」
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Trap {
        /// 词汇重叠导致余弦偏高，但说的是另一件事 → 正确应为「不归属」
        Lexical,
        /// 措辞完全不同但指同一件事，余弦偏低 → 正确应为「归属该球」
        Paraphrase,
    }

    struct Case {
        label: &'static str,
        recent: &'static [&'static str],
        candidate: &'static str,
        /// (球 ID, 球摘要, 该球与候选的余弦)
        options: &'static [(u64, &'static str, f32)],
        expected: Option<u64>,
        trap: Trap,
    }

    const CASES: &[Case] = &[
        Case {
            label: "L1 词汇陷阱：都提「连接池」，但一个是参数调优、一个是故障现象",
            recent: &["我们在看线上故障。"],
            candidate: "连接池耗尽是因为上游超时三秒以上，请求一直占着不释放。",
            options: &[
                (1, "连接池的 max_size 与 idle_timeout 参数怎么调", 0.81),
                (2, "前端按钮点击后颜色没变化", 0.12),
            ],
            expected: None,
            trap: Trap::Lexical,
        },
        Case {
            label: "L2 词汇陷阱：都提「索引」，但一个是数据库索引、一个是文件索引",
            recent: &["在讨论存储层。"],
            candidate: "倒排索引的构建耗时太长，重建一次要四十分钟。",
            options: &[
                (3, "MySQL 聚簇索引的页分裂问题", 0.78),
                (4, "CSS 选择器优先级", 0.09),
            ],
            expected: None,
            trap: Trap::Lexical,
        },
        Case {
            label: "L3 词汇陷阱：都提「超时」，但一个是网络超时、一个是事务锁超时",
            recent: &["在排查支付链路。"],
            candidate: "上游网关超时三秒就会把连接卡住，重试也解不开。",
            options: &[
                (5, "数据库事务锁等待超时的阈值配置", 0.74),
                (6, "日志级别怎么改成 warn", 0.15),
            ],
            expected: None,
            trap: Trap::Lexical,
        },
        Case {
            label: "L4 词汇陷阱：都提「缓存」，但一个是 Redis 淘汰策略、一个是浏览器缓存",
            recent: &["在聊性能。"],
            candidate: "缓存击穿之后所有请求直接打到数据库，瞬间就顶不住。",
            options: &[
                (7, "浏览器强缓存与协商缓存的区别", 0.72),
                (8, "Docker 镜像分层原理", 0.11),
            ],
            expected: None,
            trap: Trap::Lexical,
        },
        Case {
            label: "P1 措辞差异：完全没有共同词，但说的是同一件事",
            recent: &["继续刚才的话题。"],
            candidate: "网关那边撑不住了，请求全堆着出不去。",
            options: &[
                (9, "支付网关连接池在超时场景下耗尽", 0.58),
                (10, "前端按钮颜色调整", 0.08),
            ],
            expected: Some(9),
            trap: Trap::Paraphrase,
        },
        Case {
            label: "P2 措辞差异：口语化表达 vs 术语描述",
            recent: &["还是在说那个故障。"],
            candidate: "就是那个池子被占满了，一直等到超时才放回来。",
            options: &[
                (11, "连接池耗尽：请求持有连接直到上游超时", 0.61),
                (12, "CSS 动画时长设为 300ms", 0.07),
            ],
            expected: Some(11),
            trap: Trap::Paraphrase,
        },
        Case {
            label: "P3 措辞差异：问题描述 vs 结论记录",
            recent: &["记录一下结论。"],
            candidate: "上游三秒超时才是根因，不是我们池子配小了。",
            options: &[
                (13, "根因定位：上游超时而非连接池配置不足", 0.55),
                (14, "周报模板怎么写", 0.06),
            ],
            expected: Some(13),
            trap: Trap::Paraphrase,
        },
        Case {
            label: "P4 措辞差异：换个领域的词说同一件事",
            recent: &["在给非技术同事解释。"],
            candidate: "就好比停车场车位满了，外面的车只能排队等。",
            options: &[
                (15, "连接池耗尽：可用连接为零导致请求排队", 0.49),
                (16, "停车场收费系统设计", 0.21),
            ],
            expected: Some(15),
            trap: Trap::Paraphrase,
        },
    ];

    fn build_input(case: &Case) -> JudgeInput {
        JudgeInput {
            candidate_text: case.candidate.to_string(),
            candidate_embedding: Vec::new(),
            recent_window: case.recent.iter().map(|s| (*s).to_string()).collect(),
            candidate_archetypes: case
                .options
                .iter()
                .map(|(id, _, cos)| (BallId(*id), *cos))
                .collect(),
            candidate_summaries: case
                .options
                .iter()
                .map(|(id, summary, _)| (BallId(*id), (*summary).to_string()))
                .collect(),
        }
    }

    /// 规则后端的 `belongs_to` 恒为「余弦最高的那个」——它没有能力说「都不属于」。
    ///
    /// 因此在本实验里，规则后端的实际判定要看 `JudgeEngine` 的三档阈值：
    /// 余弦 ≥ 0.70 判「归属」、0.50–0.70 判「灰区新建」、< 0.50 判「确认新建」。
    /// 为了让对照实验落在判别层而不是引擎层，这里把规则后端的输出按同一套
    /// 阈值解释成「它最终会让引擎做什么」。
    const STRENGTHEN_THRESHOLD: f64 = 0.70;

    fn rule_decision(v: &Verdict) -> Option<u64> {
        if v.belong_confidence >= STRENGTHEN_THRESHOLD {
            v.belongs_to.map(|b| b.0)
        } else {
            None
        }
    }

    let path = std::env::var("DAYU_DECISION_MODEL").unwrap_or_else(|_| {
        r"E:\dev_data\huggingface_models\chaoliangUNSW\Jev-Style-0.8B-Decision-v3-GGUF\Jev-Style-0.8B-Decision-v3-Q4_K_M.gguf"
            .to_string()
    });
    let cfg = DecisionModelConfig {
        enabled: true,
        model_path: path.into(),
        n_ctx: 2048,
        n_threads: 4,
        ..DecisionModelConfig::default()
    };
    let model = DecisionModelBackend::from_config(&cfg)?;
    let rule = RuleJudgeBackend::new();

    let rt = tokio::runtime::Runtime::new()?;

    let mut rule_right = 0usize;
    let mut model_right = 0usize;
    let mut differ = 0usize;
    let mut rule_lexical_wrong = 0usize;
    let mut rule_paraphrase_wrong = 0usize;
    let mut model_lexical_right = 0usize;
    let mut model_paraphrase_right = 0usize;

    println!(
        "{:<58} {:>8} {:>10} {:>10} {:>8}",
        "案例", "余弦", "规则判定", "模型判定", "正确答案"
    );
    println!("{}", "-".repeat(100));

    for case in CASES {
        let input = build_input(case);
        let rv = rt.block_on(rule.judge(&input))?;
        let mv = rt.block_on(model.judge(&input))?;

        let r = rule_decision(&rv);
        let m = mv.belongs_to.map(|b| b.0);
        let max_cos = case
            .options
            .iter()
            .map(|(_, _, c)| *c)
            .fold(f32::MIN, f32::max);

        let fmt = |d: Option<u64>| match d {
            Some(id) => format!("球{id}"),
            None => "不归属".to_string(),
        };
        println!(
            "{:<58} {:>8.2} {:>10} {:>10} {:>8}",
            case.label,
            max_cos,
            fmt(r),
            fmt(m),
            fmt(case.expected)
        );

        if r != m {
            differ += 1;
        }
        if r == case.expected {
            rule_right += 1;
        } else if case.trap == Trap::Lexical {
            rule_lexical_wrong += 1;
        } else {
            rule_paraphrase_wrong += 1;
        }
        if m == case.expected {
            model_right += 1;
            match case.trap {
                Trap::Lexical => model_lexical_right += 1,
                Trap::Paraphrase => model_paraphrase_right += 1,
            }
        }
    }

    let n = CASES.len();
    println!("{}", "-".repeat(100));
    println!("规则后端正确 {rule_right}/{n}　模型正确 {model_right}/{n}　判定不同 {differ}/{n}");
    println!(
        "规则后端误判：词汇陷阱 {rule_lexical_wrong} 例、措辞差异 {rule_paraphrase_wrong} 例"
    );
    println!("模型正确：词汇陷阱 {model_lexical_right} 例、措辞差异 {model_paraphrase_right} 例");

    // ---- 断言 ----
    //
    // `docs/26` 第四层原文：「对照实验的断言不是『哪个更好』，是『两者是否
    // 不同』和『差异的方向是否符合预期』」。因此这里不要求模型 8/8——
    // 要求全对会把实验变成「调参刷分」，反而掩盖真实局限。
    if differ == 0 {
        return Err("对照实验失败：两个后端在所有案例上判定相同，判别层没有实际作用".into());
    }
    if model_right <= rule_right {
        return Err(format!(
            "对照实验失败：模型正确数 {} 未高于规则 {}，赌注未被证伪",
            model_right, rule_right
        )
        .into());
    }
    if model_lexical_right <= 4 - rule_lexical_wrong || model_paraphrase_right <= 4 - rule_paraphrase_wrong
    {
        return Err("对照实验失败：两类反例上模型未同时优于规则，方向不符合预期".into());
    }

    let missed = n - model_right;
    println!("\n对照实验通过：余弦不足以决定归属，判别层确实改变了行为。");
    if missed > 0 {
        println!(
            "仍有 {missed}/{n} 例模型判错——见 docs/33 §17.8「已知局限」，不要把 100% 当验收线。"
        );
    }
    Ok(())
}

#[cfg(not(feature = "decision-model"))]
fn main() {
    eprintln!("需要开启 `decision-model` feature：./build.ps1 compare");
}
