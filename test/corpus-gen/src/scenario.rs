//! 领域场景素材：12 个场景（6 领域 × 2），每个场景由若干语义单元组成。
//!
//! 设计要点：**一套场景素材，六种结构变异**（T1–T6）。
//! 变异只改「单元如何组合成 turn」和「探针怎么问」，不改场景内容本身，
//! 这样六个测试组之间的差异可归因到结构，而不是素材。
//!
//! 单元文本里的 `{slot}` 由 [`slot_values`] 的候选池填充。
//! 填充后的每个单元都记录在最终 `content` 里的字节范围，
//! `evidence` 直接按范围截取——保证「evidence 是 content 子串」这条硬约束
//! 天然成立，而不是靠事后匹配。

use crate::schema::Domain;

/// 语义单元在场景里承担的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitRole {
    /// 背景：谁、什么时候、在做什么
    Background,
    /// 约束：必须满足的条件
    Constraint,
    /// 细节：具体数值、步骤、症状
    Detail,
    /// 结论：判断或方案
    Conclusion,
    /// 纠正：否定前面说过的内容
    Correction,
    /// 干扰：与探针无关的内容
    Distractor,
    /// 问题：用户提出的疑问
    Question,
}

/// 一个语义单元。
#[derive(Debug, Clone, Copy)]
pub struct Unit {
    pub role: UnitRole,
    /// 文本模板，`{slot}` 由 [`slot_values`] 填充
    pub text: &'static str,
}

/// 一个场景。
#[derive(Debug, Clone, Copy)]
pub struct Scenario {
    pub domain: Domain,
    pub name: &'static str,
    pub units: &'static [Unit],
    /// 探针查询模板，`{slot}` 由同一场景的槽位填充
    pub query: &'static str,
    /// 核心实体词（可含 `{slot}`），用于裁剪 evidence 与校验 query 可定位性
    pub key_words: &'static [&'static str],
}

const fn u(role: UnitRole, text: &'static str) -> Unit {
    Unit { role, text }
}

// ============================================================
// 槽位候选池
// ============================================================

/// 按 `(domain, slot)` 取候选值。
///
/// 未定义的槽位返回空切片——`fill` 层会报错，而不是静默填空字符串。
pub fn slot_values(domain: Domain, slot: &str) -> &'static [&'static str] {
    match (domain, slot) {
        // ---------------- engineering ----------------
        (Domain::Engineering, "service") => &["订单服务", "支付网关", "库存服务", "风控引擎"],
        (Domain::Engineering, "symptom") => &[
            "接口偶发 502",
            "定时任务重复执行",
            "连接池耗尽",
            "缓存击穿导致雪崩",
        ],
        (Domain::Engineering, "trigger") => &[
            "每天上午十点流量高峰",
            "批量导入超过五千条",
            "上游超时三秒以上",
            "实例重启后的前两分钟",
        ],
        (Domain::Engineering, "constraint") => &[
            "不能停机",
            "必须兼容旧版本客户端",
            "内存占用不能超过 512MB",
            "响应时间必须控制在 200ms 以内",
        ],
        (Domain::Engineering, "number_low") => &["3", "5", "8", "12"],
        (Domain::Engineering, "number_high") => &["15", "20", "30", "48"],
        (Domain::Engineering, "number") => &["3", "5", "8", "12"],
        (Domain::Engineering, "metric") => &["QPS", "P99 延迟", "错误率", "GC 暂停时间"],
        (Domain::Engineering, "component") => &["连接池", "限流器", "重试策略", "熔断器"],

        // ---------------- medical ----------------
        (Domain::Medical, "number_low") => &["1", "2", "3", "5"],
        (Domain::Medical, "number_high") => &["6", "8", "10", "14"],
        (Domain::Medical, "number") => &["2", "3", "5", "8"],
        (Domain::Medical, "symptom") => &["右上腹隐痛", "晨起手指僵硬", "夜间干咳", "餐后腹胀"],
        (Domain::Medical, "duration") => &["两周", "一个月", "三个月", "半年"],
        (Domain::Medical, "accompany") => &["食欲下降", "体重减轻三公斤", "低热", "反酸"],
        (Domain::Medical, "herb") => &["黄芪", "白术", "当归", "柴胡"],
        (Domain::Medical, "classic") => &["《伤寒论》", "《金匮要略》", "《神农本草经》", "《黄帝内经》"],
        (Domain::Medical, "pattern") => &["肝郁脾虚", "脾胃虚寒", "气阴两虚", "少阳不和"],
        (Domain::Medical, "caution") => &["孕妇慎用", "不可与藜芦同用", "阴虚火旺者忌服", "长期服用需监测肝功"],

        // ---------------- legal ----------------
        (Domain::Legal, "number_low") => &["2", "3", "5", "8"],
        (Domain::Legal, "number_high") => &["10", "15", "20", "30"],
        (Domain::Legal, "number") => &["2", "3", "5", "8"],
        (Domain::Legal, "party") => &["甲方", "乙方", "承租方", "供货方"],
        (Domain::Legal, "clause") => &["付款期限", "验收标准", "违约责任", "保密义务"],
        (Domain::Legal, "term") => &["三十日", "六十日", "九十日", "一百八十日"],
        (Domain::Legal, "amount") => &["合同总额的百分之五", "合同总额的百分之十", "每日千分之一", "固定五万元"],
        (Domain::Legal, "condition") => &["书面通知后", "经双方确认后", "验收合格后", "交付完成后"],

        // ---------------- finance ----------------
        (Domain::Finance, "number_low") => &["2", "3", "5", "8"],
        (Domain::Finance, "number_high") => &["10", "15", "20", "30"],
        (Domain::Finance, "number") => &["2", "3", "5", "8"],
        (Domain::Finance, "asset") => &["沪深三百指数基金", "国债逆回购", "同业存单指数基金", "红利低波 ETF"],
        (Domain::Finance, "ratio") => &["三成", "四成", "五成", "六成"],
        (Domain::Finance, "risk") => &["最大回撤", "波动率", "久期", "信用利差"],
        (Domain::Finance, "period") => &["一年", "三年", "五年", "十年"],
        (Domain::Finance, "rate") => &["百分之三点五", "百分之四点二", "百分之五点一", "百分之六点零"],

        // ---------------- daily ----------------
        (Domain::Daily, "number_low") => &["2", "3", "5", "8"],
        (Domain::Daily, "number_high") => &["10", "15", "20", "30"],
        (Domain::Daily, "number") => &["2", "3", "5", "8"],
        (Domain::Daily, "place") => &["杭州", "成都", "青岛", "昆明"],
        (Domain::Daily, "season") => &["清明前后", "梅雨季", "深秋", "春节前"],
        (Domain::Daily, "prefer") => &["不要人多的景点", "住得离地铁近", "每天能睡到自然醒", "想吃本地小店"],
        (Domain::Daily, "ingredient") => &["五花肉", "干香菇", "黄豆", "鲫鱼"],
        (Domain::Daily, "step") => &["先焯水去腥", "小火慢炖四十分钟", "最后收汁", "提前泡发两小时"],

        // ---------------- science ----------------
        (Domain::Science, "number_low") => &["2", "3", "5", "8"],
        (Domain::Science, "number_high") => &["10", "15", "20", "30"],
        (Domain::Science, "number") => &["2", "3", "5", "8"],
        (Domain::Science, "phenomenon") => &["磁畴壁钉扎", "光催化降解速率", "超导临界温度", "酶促反应初速度"],
        (Domain::Science, "method") => &["原位X射线衍射", "扫描电镜观察", "恒电位极化曲线", "差示扫描量热"],
        (Domain::Science, "variable") => &["退火温度", "掺杂浓度", "pH 值", "冷却速率"],
        (Domain::Science, "result") => &["提升了百分之十七", "下降了百分之二十三", "出现明显拐点", "呈线性关系"],

        _ => &[],
    }
}

// ============================================================
// 场景定义
// ============================================================

pub const SCENARIOS: &[Scenario] = &[
    // ---------------- engineering ----------------
    Scenario {
        domain: Domain::Engineering,
        name: "bug-report",
        key_words: &["{symptom}"],
        units: &[
            u(UnitRole::Background, "{service}最近老是{symptom}，只在{trigger}的时候出现。"),
            u(UnitRole::Constraint, "有个硬要求：{constraint}。"),
            u(
                UnitRole::Detail,
                "我查了监控，{metric}在故障窗口里从 {number_low} 倍涨到 {number_high} 倍。",
            ),
            u(
                UnitRole::Conclusion,
                "初步判断是{component}的配置跟实际负载对不上，先把阈值调低观察一下。",
            ),
            u(UnitRole::Distractor, "对了，文档站上周换了新的主题配色。"),
        ],
        query: "{service}老是在{trigger}的时候{symptom}，到底什么原因？",
    },
    Scenario {
        domain: Domain::Engineering,
        name: "api-design",
        key_words: &["批量接口"],
        units: &[
            u(
                UnitRole::Background,
                "想给{service}加个批量接口，现在调用方一次只能提交一条，太慢了。",
            ),
            u(UnitRole::Constraint, "设计上有个约束：{constraint}。"),
            u(
                UnitRole::Detail,
                "压测过了，单条提交 {number_low} 次每秒，批量能到 {number_high} 次每秒。",
            ),
            u(
                UnitRole::Conclusion,
                "建议默认每批 {number} 条，超了就拆；{component}按批次计数，别按条。",
            ),
            u(UnitRole::Distractor, "另外团队下个月要搬工位。"),
        ],
        query: "{service}那个批量接口你打算怎么设计？",
    },
    // ---------------- medical ----------------
    Scenario {
        domain: Domain::Medical,
        name: "symptom",
        key_words: &["{symptom}"],
        units: &[
            u(
                UnitRole::Background,
                "患者{accompany}，还伴有{symptom}，已经持续{duration}了。",
            ),
            u(UnitRole::Detail, "舌淡苔白，脉沉细，面色少华，四肢欠温。"),
            u(
                UnitRole::Conclusion,
                "辨证应该是{pattern}，{classic}里有相近的条文。",
            ),
            u(
                UnitRole::Constraint,
                "用药上要注意：{caution}。",
            ),
            u(UnitRole::Distractor, "患者提到最近换了新的枕头。"),
        ],
        query: "这个人{symptom}都{duration}了，还{accompany}，你说该怎么辨证？",
    },
    Scenario {
        domain: Domain::Medical,
        name: "herb",
        key_words: &["{herb}"],
        units: &[
            u(
                UnitRole::Background,
                "想了解{herb}这味药，{classic}里是怎么说的。",
            ),
            u(UnitRole::Detail, "性味归经和常用配伍得说清楚。"),
            u(
                UnitRole::Conclusion,
                "主要用在{pattern}，常跟另一味药同用增强疗效。",
            ),
            u(UnitRole::Constraint, "禁忌是{caution}。"),
            u(UnitRole::Distractor, "药房上周刚进了一批新货。"),
        ],
        query: "{herb}在{classic}里怎么用？有什么禁忌？",
    },
    // ---------------- legal ----------------
    Scenario {
        domain: Domain::Legal,
        name: "contract",
        key_words: &["{clause}"],
        units: &[
            u(
                UnitRole::Background,
                "{party}在合同里约定了{clause}，履行期限是{term}。",
            ),
            u(
                UnitRole::Detail,
                "逾期的话按{amount}算违约金，而且要{condition}才生效。",
            ),
            u(
                UnitRole::Conclusion,
                "这个条款对{party}偏不利，我建议把{clause}改成双向对等。",
            ),
            u(UnitRole::Distractor, "合同附件里还有一份办公室平面图。"),
        ],
        query: "{party}那个合同里{clause}是怎么写的？",
    },
    Scenario {
        domain: Domain::Legal,
        name: "dispute",
        key_words: &["{clause}"],
        units: &[
            u(
                UnitRole::Background,
                "{party}没按{clause}履行，已经超过{term}了。",
            ),
            u(UnitRole::Detail, "对方主张按{amount}索赔，理由是{condition}。"),
            u(
                UnitRole::Conclusion,
                "从证据看{party}过错比较明显，不过{amount}的计算基数可以争。",
            ),
            u(UnitRole::Distractor, "双方之前还有过一次合作，但那次的合同已经履行完了。"),
        ],
        query: "{party}没按{clause}履行，对方要{amount}，这索赔站得住吗？",
    },
    // ---------------- finance ----------------
    Scenario {
        domain: Domain::Finance,
        name: "portfolio",
        key_words: &["{asset}"],
        units: &[
            u(
                UnitRole::Background,
                "打算把{ratio}的仓位放在{asset}，持有{period}。",
            ),
            u(
                UnitRole::Detail,
                "主要看{risk}，历史上这个组合的{risk}大概在百分之十几。",
            ),
            u(
                UnitRole::Conclusion,
                "{period}的期限的话，这个比例能接受，但每季度得再平衡一次。",
            ),
            u(UnitRole::Distractor, "券商App最近改版了。"),
        ],
        query: "{asset}放{ratio}、拿{period}，{risk}要怎么控？",
    },
    Scenario {
        domain: Domain::Finance,
        name: "loan",
        key_words: &["{rate}"],
        units: &[
            u(
                UnitRole::Background,
                "有笔{period}期的贷款，年化利率{rate}。",
            ),
            u(
                UnitRole::Detail,
                "等额本息和先息后本两种还法，总利息差了将近两成。",
            ),
            u(
                UnitRole::Conclusion,
                "现金流稳就选等额本息，前期回款慢就选先息后本。",
            ),
            u(UnitRole::Distractor, "银行网点周末不营业。"),
        ],
        query: "{period}期、利率{rate}，等额本息和先息后本选哪个？",
    },
    // ---------------- daily ----------------
    Scenario {
        domain: Domain::Daily,
        name: "travel",
        key_words: &["{place}"],
        units: &[
            u(
                UnitRole::Background,
                "{season}想去{place}待几天，三四天的行程，不想赶。",
            ),
            u(
                UnitRole::Constraint,
                "几个硬要求：{prefer}，而且别排太满。",
            ),
            u(
                UnitRole::Detail,
                "预算控制在人均 {number} 千以内。",
            ),
            u(
                UnitRole::Conclusion,
                "建议住老城区，白天走街串巷，晚上找本地小馆。",
            ),
            u(UnitRole::Distractor, "上次去另一个城市赶上修路，绕了很久。"),
        ],
        query: "{season}去{place}，{prefer}，你帮我排个行程？",
    },
    Scenario {
        domain: Domain::Daily,
        name: "cooking",
        key_words: &["{ingredient}"],
        units: &[
            u(UnitRole::Background, "想做道{ingredient}的菜，家里人都爱吃，但我总做不好。"),
            u(UnitRole::Detail, "关键是{step}，火候不能急，中途别频繁翻动。"),
            u(
                UnitRole::Conclusion,
                "调味只要盐和一点点糖，别的都别放，不然盖住本味。",
            ),
            u(UnitRole::Distractor, "厨房的抽油烟机该洗了。"),
        ],
        query: "{ingredient}怎么弄才不腥不老？",
    },
    // ---------------- science ----------------
    Scenario {
        domain: Domain::Science,
        name: "experiment",
        key_words: &["{phenomenon}"],
        units: &[
            u(
                UnitRole::Background,
                "研究{phenomenon}，用{method}测了一批样品。",
            ),
            u(
                UnitRole::Detail,
                "把{variable}从低到高扫了一遍，{result}。",
            ),
            u(
                UnitRole::Conclusion,
                "拐点出现在中间区间，说明存在一个最优{variable}。",
            ),
            u(UnitRole::Distractor, "实验室的恒温箱上周刚校准过。"),
        ],
        query: "{phenomenon}跟{variable}是什么关系？",
    },
    Scenario {
        domain: Domain::Science,
        name: "theory",
        key_words: &["{phenomenon}"],
        units: &[
            u(
                UnitRole::Background,
                "关于{phenomenon}的机制，现在有两种解释。",
            ),
            u(
                UnitRole::Detail,
                "一种认为受{variable}主导，另一种觉得是界面效应。",
            ),
            u(
                UnitRole::Conclusion,
                "用{method}能把两者分开，关键看{result}。",
            ),
            u(UnitRole::Distractor, "隔壁组在做完全不相关的课题。"),
        ],
        query: "{phenomenon}那两种解释，怎么区分？",
    },
];

/// 取某领域的所有场景。
pub fn scenarios_of(domain: Domain) -> impl Iterator<Item = &'static Scenario> {
    SCENARIOS.iter().filter(move |s| s.domain == domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_domain_has_two_scenarios() {
        for d in Domain::ALL {
            let n = scenarios_of(d).count();
            assert_eq!(n, 2, "领域 {d} 有 {n} 个场景，期望 2");
        }
    }

    #[test]
    fn every_scenario_has_background_and_conclusion() {
        for s in SCENARIOS {
            let roles: Vec<_> = s.units.iter().map(|u| u.role).collect();
            assert!(
                roles.contains(&UnitRole::Background),
                "{} 缺 Background",
                s.name
            );
            assert!(
                roles.contains(&UnitRole::Conclusion),
                "{} 缺 Conclusion",
                s.name
            );
        }
    }

    /// 模板里出现的每个 `{slot}` 都必须在该领域的槽位池里有候选值。
    #[test]
    fn all_slots_resolvable() {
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

        for s in SCENARIOS {
            for slot in slots_in(s.query) {
                assert!(
                    !slot_values(s.domain, slot).is_empty(),
                    "{} 的 query 引用了未定义的槽位 `{slot}`",
                    s.name
                );
            }
            for unit in s.units {
                for slot in slots_in(unit.text) {
                    assert!(
                        !slot_values(s.domain, slot).is_empty(),
                        "{} 的 unit 引用了未定义的槽位 `{slot}`",
                        s.name
                    );
                }
            }
        }
    }

    #[test]
    fn scenario_names_unique_per_domain() {
        let mut seen = std::collections::HashSet::new();
        for s in SCENARIOS {
            assert!(
                seen.insert((s.domain, s.name)),
                "重复场景: {}/{}",
                s.domain,
                s.name
            );
        }
    }
}
