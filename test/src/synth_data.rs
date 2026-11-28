//! 可控密度的合成语料（从 code/lib/corpus-synth.cjs 机械转换，勿手工改）
//!
//! 数据表由脚本生成。语义设计说明见原 cjs 文件头部注释。

/// 一个话题：5 个名词 + 所属领域
pub struct Topic {
    pub id: &'static str,
    pub domain: &'static str,
    pub nouns: &'static [&'static str],
}

/// 领域词池：动作 / 方案 / 效果各 6 个
pub struct Pools {
    pub domain: &'static str,
    pub actions: &'static [&'static str],
    pub plans: &'static [&'static str],
    pub effects: &'static [&'static str],
}

/// 15 个领域 × 4 子话题 = 60 个话题
pub const TOPICS: &[Topic] = &[
    Topic { id: "rust-err", domain: "编程", nouns: &["unwrap", "expect", "Result", "panic", "错误链"] },
    Topic { id: "rust-perf", domain: "编程", nouns: &["堆分配", "clone", "借用检查", "迭代器链", "内联"] },
    Topic { id: "build", domain: "编程", nouns: &["编译时间", "增量编译", "链接阶段", "依赖树", "缓存"] },
    Topic { id: "test", domain: "编程", nouns: &["单元测试", "集成测试", "fixture", "断言", "覆盖率"] },
    Topic { id: "index", domain: "数据库", nouns: &["联合索引", "执行计划", "回表", "覆盖索引", "索引下推"] },
    Topic { id: "slow", domain: "数据库", nouns: &["慢查询", "全表扫描", "锁等待", "连接数", "缓冲池"] },
    Topic { id: "replica", domain: "数据库", nouns: &["主从延迟", "半同步", "只读副本", "切换", "一致性"] },
    Topic { id: "migrate", domain: "数据库", nouns: &["迁移脚本", "双写", "灰度切换", "回滚点", "数据校验"] },
    Topic { id: "deploy", domain: "运维", nouns: &["灰度发布", "回滚", "蓝绿部署", "探针", "发布窗口"] },
    Topic { id: "alert", domain: "运维", nouns: &["告警风暴", "阈值", "抑制规则", "值班", "误报"] },
    Topic { id: "container", domain: "运维", nouns: &["OOMKilled", "资源限制", "探针失败", "重启", "节点压力"] },
    Topic { id: "log", domain: "运维", nouns: &["日志采集", "采样率", "存储成本", "检索延迟", "轮转"] },
    Topic { id: "metric", domain: "产品", nouns: &["留存率", "转化漏斗", "活跃度", "季节性", "同比"] },
    Topic { id: "feature", domain: "产品", nouns: &["新功能", "使用率", "下线", "灰度人群", "反馈"] },
    Topic { id: "flow", domain: "产品", nouns: &["注册流程", "表单字段", "引导页", "流失点", "埋点"] },
    Topic { id: "report", domain: "产品", nouns: &["报表口径", "数据对账", "指标定义", "取数逻辑", "口径漂移"] },
    Topic { id: "meeting", domain: "管理", nouns: &["议题", "会议纪要", "决策记录", "参会人", "时长"] },
    Topic { id: "report-up", domain: "管理", nouns: &["汇报结构", "结论先行", "数据支撑", "风险提示", "下一步"] },
    Topic { id: "conflict", domain: "管理", nouns: &["反对意见", "分歧点", "共识", "对齐会", "决策人"] },
    Topic { id: "plan", domain: "管理", nouns: &["排期", "里程碑", "依赖方", "缓冲时间", "验收标准"] },
    Topic { id: "knee", domain: "健康", nouns: &["跑步膝盖", "落地姿势", "跑量", "拉伸", "恢复"] },
    Topic { id: "waist", domain: "健康", nouns: &["久坐腰疼", "坐姿", "核心力量", "站立办公", "热敷"] },
    Topic { id: "sleep", domain: "健康", nouns: &["入睡时间", "睡前屏幕", "咖啡因", "作息", "午睡"] },
    Topic { id: "diet", domain: "健康", nouns: &["蛋白质摄入", "精制糖", "膳食纤维", "喝水", "三餐规律"] },
    Topic { id: "beef", domain: "烹饪", nouns: &["炖牛肉", "焯水", "火候", "收汁", "筋膜"] },
    Topic { id: "egg", domain: "烹饪", nouns: &["蒸蛋羹", "蛋水比例", "过筛", "保鲜膜", "蒸制时间"] },
    Topic { id: "veg", domain: "烹饪", nouns: &["炒青菜", "锅气", "控水", "蒜末", "出锅时机"] },
    Topic { id: "soup", domain: "烹饪", nouns: &["煲汤", "撇沫", "小火", "食材顺序", "盐量"] },
    Topic { id: "salary", domain: "理财", nouns: &["工资分配", "应急金", "固定支出", "储蓄率", "自动转账"] },
    Topic { id: "credit", domain: "理财", nouns: &["信用卡分期", "年化利率", "手续费", "免息期", "征信"] },
    Topic { id: "invest", domain: "理财", nouns: &["定投", "仓位", "再平衡", "回撤", "止盈线"] },
    Topic { id: "insure", domain: "理财", nouns: &["医疗险", "免赔额", "保额", "续保", "健康告知"] },
    Topic { id: "plateau", domain: "旅行", nouns: &["高原反应", "红景天", "海拔适应", "氧气瓶", "行程强度"] },
    Topic { id: "hotel", domain: "旅行", nouns: &["酒店位置", "退改政策", "房型", "隔音", "押金"] },
    Topic { id: "flight", domain: "旅行", nouns: &["转机时间", "行李额", "值机", "延误", "选座"] },
    Topic { id: "pack", domain: "旅行", nouns: &["行李清单", "充电器", "药品", "证件备份", "轻量化"] },
    Topic { id: "memory", domain: "学习", nouns: &["间隔重复", "主动回忆", "笔记结构", "复习节奏", "遗忘曲线"] },
    Topic { id: "focus", domain: "学习", nouns: &["走神", "番茄钟", "环境噪音", "任务拆分", "手机干扰"] },
    Topic { id: "read", domain: "学习", nouns: &["读书笔记", "略读", "精读", "主题阅读", "输出"] },
    Topic { id: "skill", domain: "学习", nouns: &["刻意练习", "反馈闭环", "难度梯度", "拆解动作", "教练"] },
    Topic { id: "disagree", domain: "沟通", nouns: &["反对意见", "措辞", "场合", "私下沟通", "事实依据"] },
    Topic { id: "explain", domain: "沟通", nouns: &["技术方案", "类比", "听众背景", "术语密度", "图示"] },
    Topic { id: "feedback", domain: "沟通", nouns: &["负面反馈", "具体行为", "影响", "改进建议", "跟进"] },
    Topic { id: "negotiate", domain: "沟通", nouns: &["谈判筹码", "底线", "让步节奏", "替代方案", "共识区间"] },
    Topic { id: "storage", domain: "家居", nouns: &["储物空间", "垂直收纳", "分类标签", "隐藏柜", "断舍离"] },
    Topic { id: "clean", domain: "家居", nouns: &["家电清洗", "滤网", "除垢", "周期", "拆洗"] },
    Topic { id: "light", domain: "家居", nouns: &["主灯", "辅助光", "色温", "眩光", "调光"] },
    Topic { id: "noise", domain: "家居", nouns: &["楼上噪音", "隔音棉", "地毯", "白噪音", "沟通"] },
    Topic { id: "anxiety", domain: "心理", nouns: &["焦虑", "呼吸练习", "灾难化想象", "身体反应", "接纳"] },
    Topic { id: "procrast", domain: "心理", nouns: &["拖延", "启动成本", "两分钟法则", "任务颗粒度", "即时奖励"] },
    Topic { id: "mood", domain: "心理", nouns: &["情绪低落", "光照", "运动", "社交", "作息"] },
    Topic { id: "boundary", domain: "心理", nouns: &["边界感", "拒绝", "过度承担", "内疚", "优先级"] },
    Topic { id: "opening", domain: "写作", nouns: &["开头", "钩子", "场景", "问题", "反差"] },
    Topic { id: "concise", domain: "写作", nouns: &["冗长", "被动语态", "副词", "长句", "删减"] },
    Topic { id: "structure", domain: "写作", nouns: &["结构", "小标题", "段落长度", "过渡句", "收尾"] },
    Topic { id: "style", domain: "写作", nouns: &["语气", "人称", "例子密度", "术语", "节奏"] },
    Topic { id: "compose", domain: "摄影", nouns: &["构图", "三分线", "前景", "留白", "引导线"] },
    Topic { id: "light", domain: "摄影", nouns: &["光线", "逆光", "黄金时刻", "柔光", "反光板"] },
    Topic { id: "portrait", domain: "摄影", nouns: &["人像", "焦段", "眼神光", "背景虚化", "姿态"] },
    Topic { id: "edit", domain: "摄影", nouns: &["后期", "白平衡", "对比度", "锐化", "裁切"] },
];

pub const POOLS: &[Pools] = &[
    Pools { domain: "编程", actions: &["换掉", "重构", "拆开", "合并", "加上", "去掉"], plans: &["统一规范", "补上日志", "抽成小函数", "换一种写法", "加一层封装", "分阶段改"], effects: &["排查快多了", "性能提升明显", "维护成本降了", "出错少了很多", "调试方便了", "上线更稳"] },
    Pools { domain: "数据库", actions: &["加上", "去掉", "重写", "拆分", "合并", "调整"], plans: &["换执行计划", "加联合索引", "分库分表", "读写分离", "加缓存", "改批次大小"], effects: &["查询从秒级到毫秒", "锁等待没了", "延迟稳定了", "资源占用降了", "抖动小了", "扩容压力小了"] },
    Pools { domain: "运维", actions: &["调整", "加上", "收紧", "放开", "拆分", "合并"], plans: &["改阈值", "加抑制规则", "缩灰度范围", "加探针", "换时间窗", "补回滚脚本"], effects: &["误报少了很多", "发布更稳", "故障恢复更快", "告警能看了", "重启次数降了", "成本下来了"] },
    Pools { domain: "产品", actions: &["简化", "拆分", "合并", "去掉", "加上", "重排"], plans: &["减少字段", "加默认值", "改引导顺序", "换文案", "加埋点", "做 A/B"], effects: &["完成率涨了", "流失点前移了", "反馈变好了", "数据能看清了", "转化提高了", "投诉少了"] },
    Pools { domain: "管理", actions: &["提前", "压缩", "拆细", "合并", "固定", "公开"], plans: &["发议题", "写纪要", "定决策人", "留缓冲", "设里程碑", "加验收标准"], effects: &["讨论效率高了", "返工少了", "推进更顺", "扯皮少了", "节奏清楚了", "风险早暴露"] },
    Pools { domain: "健康", actions: &["减少", "增加", "调整", "固定", "放缓", "加强"], plans: &["降跑量", "改姿势", "加拉伸", "缩短时长", "换时间段", "补蛋白"], effects: &["疼得轻了", "恢复快了", "睡眠好了", "精神好多了", "体感轻松了", "指标稳了"] },
    Pools { domain: "烹饪", actions: &["改成", "提前", "缩短", "延长", "换成", "加上"], plans: &["小火慢炖", "先焯水", "过筛一遍", "盖保鲜膜", "控干水分", "最后放盐"], effects: &["口感嫩了", "味道进去了", "卖相好了", "不容易老", "汤汁更浓", "不腥了"] },
    Pools { domain: "理财", actions: &["改成", "拆分", "固定", "提前", "延后", "取消"], plans: &["自动转账", "先存应急金", "算清年化", "控制仓位", "设止盈线", "对比条款"], effects: &["心里有数了", "成本看清了", "压力小了", "回撤可控", "不再乱花", "保障够了"] },
    Pools { domain: "旅行", actions: &["提前", "换成", "缩短", "延长", "加上", "去掉"], plans: &["订靠地铁的", "留转机时间", "放缓行程", "带氧气瓶", "备份证件", "轻装"], effects: &["少受罪了", "时间更从容", "踩坑少了", "身体扛得住", "临时变故不慌", "行李轻便"] },
    Pools { domain: "学习", actions: &["改成", "拆成", "固定", "缩短", "加上", "去掉"], plans: &["间隔复习", "主动回忆", "番茄钟", "任务拆分", "关掉手机", "做输出"], effects: &["记得更牢", "专注久了", "效率高了", "不容易放弃", "理解更深", "进度看得见"] },
    Pools { domain: "沟通", actions: &["换成", "提前", "私下", "公开", "拆开", "合并"], plans: &["先说结论", "给事实依据", "用类比", "降术语密度", "约一对一", "留改进建议"], effects: &["对方听得进", "分歧变少了", "误会少了", "推进更快", "关系更顺", "共识容易达成"] },
    Pools { domain: "家居", actions: &["加上", "去掉", "换成", "固定", "拆分", "合并"], plans: &["垂直收纳", "打标签", "定期清洗", "换色温", "加隔音", "断舍离"], effects: &["空间大了", "找东西快了", "干净多了", "眼睛舒服", "安静多了", "心情好"] },
    Pools { domain: "心理", actions: &["改成", "拆成", "固定", "减少", "增加", "接受"], plans: &["呼吸练习", "两分钟法则", "降低启动成本", "晒点太阳", "设边界", "写下担心"], effects: &["没那么慌了", "能开始了", "情绪稳了", "睡得着", "内耗少了", "轻松一些"] },
    Pools { domain: "写作", actions: &["改成", "去掉", "缩短", "加上", "换成", "重排"], plans: &["结论先行", "删掉副词", "拆长句", "加小标题", "换主动语态", "补个例子"], effects: &["读起来顺了", "重点清楚了", "不啰嗦了", "节奏好", "更有说服力", "完读率高了"] },
    Pools { domain: "摄影", actions: &["改成", "加上", "去掉", "换成", "调整", "留出"], plans: &["三分构图", "留白", "找前景", "等黄金时刻", "用柔光", "裁掉杂乱"], effects: &["画面干净了", "主体突出了", "光更柔", "层次出来了", "氛围好", "出片率高"] },
];

/// 四个句式模板：轮换使用，避免所有句子同一结构
///
/// 每条记忆带**三个**同话题名词。只带一个时同话题余弦只有 0.65 左右，
/// 而跨领域能到 0.44——句式骨架和「变好了」类效果词跨领域共享。
pub fn template(
    k: usize,
    action: &str,
    n1: &str,
    n2: &str,
    n3: &str,
    plan: &str,
    effect: &str,
) -> String {
    match k % 4 {
        0 => format!("把{n1}、{n2}和{n3}{action}了，{plan}，{effect}"),
        1 => format!("{n1}和{n2}的{n3}{action}了一下，{plan}之后{effect}"),
        2 => format!("上次{action}{n1}时顺带看了{n2}和{n3}，{plan}，{effect}"),
        _ => format!("关于{n1}、{n2}和{n3}，{action}成{plan}，{effect}"),
    }
}
