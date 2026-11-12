// 可控密度的合成语料
//
// 现有 `corpus.cjs` 的问题是「375 条基础句 × 不同前缀」——文本唯一但语义只有
// 375 种。规模一上去，同一条记忆被复制几十份，强关联球里全是副本，
// 测出来的覆盖率没有意义。
//
// 这里换一种构造：**话题簇**。
//
// ```text
// 15 领域 × 4 子话题 = 60 个话题
// 每个话题：5 个名词 × 6 动作 × 6 方案 × 6 效果 × 4 模板 = 4320 条不同表述
// ```
//
// 语义分层由「共享哪些词」决定：
//
// | 关系 | 共享 | 预期余弦 |
// |:--|:--|:--|
// | 同话题 | 5 个名词 + 动作/方案/效果池 | 0.55 – 0.85（强关联） |
// | 同领域不同话题 | 动作/方案/效果池 | 0.30 – 0.55（印象） |
// | 跨领域 | 只有通用句式 | < 0.30（无关） |
//
// 于是「相关球密度」变成可算的：
//
// ```text
// N 球，60 话题 → 每话题 N/60 条
// 强关联 = N/60        （5.0% @ N=10000，1.7% @ N=30000）
// 印象   = N/15        （20%  @ N=10000）
// ```
//
// 这个密度才接近真实记忆系统：问一件事，库里有一小撮直接相关的、
// 一堆隐约相关的、和绝大多数无关的。

/** 15 个领域，每个 4 个子话题，每个子话题 5 个名词 */
const DOMAINS = [
  {
    name: '编程',
    topics: [
      { id: 'rust-err', nouns: ['unwrap', 'expect', 'Result', 'panic', '错误链'] },
      { id: 'rust-perf', nouns: ['堆分配', 'clone', '借用检查', '迭代器链', '内联'] },
      { id: 'build', nouns: ['编译时间', '增量编译', '链接阶段', '依赖树', '缓存'] },
      { id: 'test', nouns: ['单元测试', '集成测试', 'fixture', '断言', '覆盖率'] },
    ],
  },
  {
    name: '数据库',
    topics: [
      { id: 'index', nouns: ['联合索引', '执行计划', '回表', '覆盖索引', '索引下推'] },
      { id: 'slow', nouns: ['慢查询', '全表扫描', '锁等待', '连接数', '缓冲池'] },
      { id: 'replica', nouns: ['主从延迟', '半同步', '只读副本', '切换', '一致性'] },
      { id: 'migrate', nouns: ['迁移脚本', '双写', '灰度切换', '回滚点', '数据校验'] },
    ],
  },
  {
    name: '运维',
    topics: [
      { id: 'deploy', nouns: ['灰度发布', '回滚', '蓝绿部署', '探针', '发布窗口'] },
      { id: 'alert', nouns: ['告警风暴', '阈值', '抑制规则', '值班', '误报'] },
      { id: 'container', nouns: ['OOMKilled', '资源限制', '探针失败', '重启', '节点压力'] },
      { id: 'log', nouns: ['日志采集', '采样率', '存储成本', '检索延迟', '轮转'] },
    ],
  },
  {
    name: '产品',
    topics: [
      { id: 'metric', nouns: ['留存率', '转化漏斗', '活跃度', '季节性', '同比'] },
      { id: 'feature', nouns: ['新功能', '使用率', '下线', '灰度人群', '反馈'] },
      { id: 'flow', nouns: ['注册流程', '表单字段', '引导页', '流失点', '埋点'] },
      { id: 'report', nouns: ['报表口径', '数据对账', '指标定义', '取数逻辑', '口径漂移'] },
    ],
  },
  {
    name: '管理',
    topics: [
      { id: 'meeting', nouns: ['议题', '会议纪要', '决策记录', '参会人', '时长'] },
      { id: 'report-up', nouns: ['汇报结构', '结论先行', '数据支撑', '风险提示', '下一步'] },
      { id: 'conflict', nouns: ['反对意见', '分歧点', '共识', '对齐会', '决策人'] },
      { id: 'plan', nouns: ['排期', '里程碑', '依赖方', '缓冲时间', '验收标准'] },
    ],
  },
  {
    name: '健康',
    topics: [
      { id: 'knee', nouns: ['跑步膝盖', '落地姿势', '跑量', '拉伸', '恢复'] },
      { id: 'waist', nouns: ['久坐腰疼', '坐姿', '核心力量', '站立办公', '热敷'] },
      { id: 'sleep', nouns: ['入睡时间', '睡前屏幕', '咖啡因', '作息', '午睡'] },
      { id: 'diet', nouns: ['蛋白质摄入', '精制糖', '膳食纤维', '喝水', '三餐规律'] },
    ],
  },
  {
    name: '烹饪',
    topics: [
      { id: 'beef', nouns: ['炖牛肉', '焯水', '火候', '收汁', '筋膜'] },
      { id: 'egg', nouns: ['蒸蛋羹', '蛋水比例', '过筛', '保鲜膜', '蒸制时间'] },
      { id: 'veg', nouns: ['炒青菜', '锅气', '控水', '蒜末', '出锅时机'] },
      { id: 'soup', nouns: ['煲汤', '撇沫', '小火', '食材顺序', '盐量'] },
    ],
  },
  {
    name: '理财',
    topics: [
      { id: 'salary', nouns: ['工资分配', '应急金', '固定支出', '储蓄率', '自动转账'] },
      { id: 'credit', nouns: ['信用卡分期', '年化利率', '手续费', '免息期', '征信'] },
      { id: 'invest', nouns: ['定投', '仓位', '再平衡', '回撤', '止盈线'] },
      { id: 'insure', nouns: ['医疗险', '免赔额', '保额', '续保', '健康告知'] },
    ],
  },
  {
    name: '旅行',
    topics: [
      { id: 'plateau', nouns: ['高原反应', '红景天', '海拔适应', '氧气瓶', '行程强度'] },
      { id: 'hotel', nouns: ['酒店位置', '退改政策', '房型', '隔音', '押金'] },
      { id: 'flight', nouns: ['转机时间', '行李额', '值机', '延误', '选座'] },
      { id: 'pack', nouns: ['行李清单', '充电器', '药品', '证件备份', '轻量化'] },
    ],
  },
  {
    name: '学习',
    topics: [
      { id: 'memory', nouns: ['间隔重复', '主动回忆', '笔记结构', '复习节奏', '遗忘曲线'] },
      { id: 'focus', nouns: ['走神', '番茄钟', '环境噪音', '任务拆分', '手机干扰'] },
      { id: 'read', nouns: ['读书笔记', '略读', '精读', '主题阅读', '输出'] },
      { id: 'skill', nouns: ['刻意练习', '反馈闭环', '难度梯度', '拆解动作', '教练'] },
    ],
  },
  {
    name: '沟通',
    topics: [
      { id: 'disagree', nouns: ['反对意见', '措辞', '场合', '私下沟通', '事实依据'] },
      { id: 'explain', nouns: ['技术方案', '类比', '听众背景', '术语密度', '图示'] },
      { id: 'feedback', nouns: ['负面反馈', '具体行为', '影响', '改进建议', '跟进'] },
      { id: 'negotiate', nouns: ['谈判筹码', '底线', '让步节奏', '替代方案', '共识区间'] },
    ],
  },
  {
    name: '家居',
    topics: [
      { id: 'storage', nouns: ['储物空间', '垂直收纳', '分类标签', '隐藏柜', '断舍离'] },
      { id: 'clean', nouns: ['家电清洗', '滤网', '除垢', '周期', '拆洗'] },
      { id: 'light', nouns: ['主灯', '辅助光', '色温', '眩光', '调光'] },
      { id: 'noise', nouns: ['楼上噪音', '隔音棉', '地毯', '白噪音', '沟通'] },
    ],
  },
  {
    name: '心理',
    topics: [
      { id: 'anxiety', nouns: ['焦虑', '呼吸练习', '灾难化想象', '身体反应', '接纳'] },
      { id: 'procrast', nouns: ['拖延', '启动成本', '两分钟法则', '任务颗粒度', '即时奖励'] },
      { id: 'mood', nouns: ['情绪低落', '光照', '运动', '社交', '作息'] },
      { id: 'boundary', nouns: ['边界感', '拒绝', '过度承担', '内疚', '优先级'] },
    ],
  },
  {
    name: '写作',
    topics: [
      { id: 'opening', nouns: ['开头', '钩子', '场景', '问题', '反差'] },
      { id: 'concise', nouns: ['冗长', '被动语态', '副词', '长句', '删减'] },
      { id: 'structure', nouns: ['结构', '小标题', '段落长度', '过渡句', '收尾'] },
      { id: 'style', nouns: ['语气', '人称', '例子密度', '术语', '节奏'] },
    ],
  },
  {
    name: '摄影',
    topics: [
      { id: 'compose', nouns: ['构图', '三分线', '前景', '留白', '引导线'] },
      { id: 'light', nouns: ['光线', '逆光', '黄金时刻', '柔光', '反光板'] },
      { id: 'portrait', nouns: ['人像', '焦段', '眼神光', '背景虚化', '姿态'] },
      { id: 'edit', nouns: ['后期', '白平衡', '对比度', '锐化', '裁切'] },
    ],
  },
];

/** 领域级共享的动作 / 方案 / 效果池——同领域不同话题的余弦就来自这部分 */
const POOLS = {
  编程: {
    actions: ['换掉', '重构', '拆开', '合并', '加上', '去掉'],
    plans: ['统一规范', '补上日志', '抽成小函数', '换一种写法', '加一层封装', '分阶段改'],
    effects: ['排查快多了', '性能提升明显', '维护成本降了', '出错少了很多', '调试方便了', '上线更稳'],
  },
  数据库: {
    actions: ['加上', '去掉', '重写', '拆分', '合并', '调整'],
    plans: ['换执行计划', '加联合索引', '分库分表', '读写分离', '加缓存', '改批次大小'],
    effects: ['查询从秒级到毫秒', '锁等待没了', '延迟稳定了', '资源占用降了', '抖动小了', '扩容压力小了'],
  },
  运维: {
    actions: ['调整', '加上', '收紧', '放开', '拆分', '合并'],
    plans: ['改阈值', '加抑制规则', '缩灰度范围', '加探针', '换时间窗', '补回滚脚本'],
    effects: ['误报少了很多', '发布更稳', '故障恢复更快', '告警能看了', '重启次数降了', '成本下来了'],
  },
  产品: {
    actions: ['简化', '拆分', '合并', '去掉', '加上', '重排'],
    plans: ['减少字段', '加默认值', '改引导顺序', '换文案', '加埋点', '做 A/B'],
    effects: ['完成率涨了', '流失点前移了', '反馈变好了', '数据能看清了', '转化提高了', '投诉少了'],
  },
  管理: {
    actions: ['提前', '压缩', '拆细', '合并', '固定', '公开'],
    plans: ['发议题', '写纪要', '定决策人', '留缓冲', '设里程碑', '加验收标准'],
    effects: ['讨论效率高了', '返工少了', '推进更顺', '扯皮少了', '节奏清楚了', '风险早暴露'],
  },
  健康: {
    actions: ['减少', '增加', '调整', '固定', '放缓', '加强'],
    plans: ['降跑量', '改姿势', '加拉伸', '缩短时长', '换时间段', '补蛋白'],
    effects: ['疼得轻了', '恢复快了', '睡眠好了', '精神好多了', '体感轻松了', '指标稳了'],
  },
  烹饪: {
    actions: ['改成', '提前', '缩短', '延长', '换成', '加上'],
    plans: ['小火慢炖', '先焯水', '过筛一遍', '盖保鲜膜', '控干水分', '最后放盐'],
    effects: ['口感嫩了', '味道进去了', '卖相好了', '不容易老', '汤汁更浓', '不腥了'],
  },
  理财: {
    actions: ['改成', '拆分', '固定', '提前', '延后', '取消'],
    plans: ['自动转账', '先存应急金', '算清年化', '控制仓位', '设止盈线', '对比条款'],
    effects: ['心里有数了', '成本看清了', '压力小了', '回撤可控', '不再乱花', '保障够了'],
  },
  旅行: {
    actions: ['提前', '换成', '缩短', '延长', '加上', '去掉'],
    plans: ['订靠地铁的', '留转机时间', '放缓行程', '带氧气瓶', '备份证件', '轻装'],
    effects: ['少受罪了', '时间更从容', '踩坑少了', '身体扛得住', '临时变故不慌', '行李轻便'],
  },
  学习: {
    actions: ['改成', '拆成', '固定', '缩短', '加上', '去掉'],
    plans: ['间隔复习', '主动回忆', '番茄钟', '任务拆分', '关掉手机', '做输出'],
    effects: ['记得更牢', '专注久了', '效率高了', '不容易放弃', '理解更深', '进度看得见'],
  },
  沟通: {
    actions: ['换成', '提前', '私下', '公开', '拆开', '合并'],
    plans: ['先说结论', '给事实依据', '用类比', '降术语密度', '约一对一', '留改进建议'],
    effects: ['对方听得进', '分歧变少了', '误会少了', '推进更快', '关系更顺', '共识容易达成'],
  },
  家居: {
    actions: ['加上', '去掉', '换成', '固定', '拆分', '合并'],
    plans: ['垂直收纳', '打标签', '定期清洗', '换色温', '加隔音', '断舍离'],
    effects: ['空间大了', '找东西快了', '干净多了', '眼睛舒服', '安静多了', '心情好'],
  },
  心理: {
    actions: ['改成', '拆成', '固定', '减少', '增加', '接受'],
    plans: ['呼吸练习', '两分钟法则', '降低启动成本', '晒点太阳', '设边界', '写下担心'],
    effects: ['没那么慌了', '能开始了', '情绪稳了', '睡得着', '内耗少了', '轻松一些'],
  },
  写作: {
    actions: ['改成', '去掉', '缩短', '加上', '换成', '重排'],
    plans: ['结论先行', '删掉副词', '拆长句', '加小标题', '换主动语态', '补个例子'],
    effects: ['读起来顺了', '重点清楚了', '不啰嗦了', '节奏好', '更有说服力', '完读率高了'],
  },
  摄影: {
    actions: ['改成', '加上', '去掉', '换成', '调整', '留出'],
    plans: ['三分构图', '留白', '找前景', '等黄金时刻', '用柔光', '裁掉杂乱'],
    effects: ['画面干净了', '主体突出了', '光更柔', '层次出来了', '氛围好', '出片率高'],
  },
};

/** 四个句式模板：轮换使用，避免所有句子同一结构 */
//
// 每条记忆带 **两个** 同话题名词。只带一个时同话题余弦只有 0.65 左右，
// 而跨领域能到 0.44——因为句式骨架和「变好了」类效果词跨领域共享。
// 两个名词把同话题拉高到 0.7+，区分度才够。
const TEMPLATES = [
  (a, n1, n2, n3, p, e) => `把${n1}、${n2}和${n3}${a}了，${p}，${e}`,
  (a, n1, n2, n3, p, e) => `${n1}和${n2}的${n3}${a}了一下，${p}之后${e}`,
  (a, n1, n2, n3, p, e) => `上次${a}${n1}时顺带看了${n2}和${n3}，${p}，${e}`,
  (a, n1, n2, n3, p, e) => `关于${n1}、${n2}和${n3}，${a}成${p}，${e}`,
];

/** 确定性伪随机：同一个 seed 永远产生同一份语料 */
function rng(seed) {
  let s = seed >>> 0;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 4294967296;
  };
}

/** 话题 id 的稳定散列，用来把领域词池切成两半 */
function hashCode(s) {
  let h = 0;
  for (const c of s) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  return h;
}

/**
 * 按话题把领域词池切成两半，每半 3 个
 *
 * 领域池直接给全部话题用时，同领域不同话题也共享动作/方案/效果，
 * 余弦能到 0.70——与同话题（0.78）几乎分不开。按奇偶切开后，
 * 同领域相邻话题的词池完全不重叠，同领域余弦降到「只靠领域前缀和句式」的 0.5 左右。
 */
function halfPool(arr, topicId) {
  const h = hashCode(topicId) % 2;
  const half = arr.filter((_, i) => i % 2 === h);
  return half.length ? half : arr;
}

/** 扁平话题表：`{ id, domain, nouns, pools }` */
function topics() {
  const out = [];
  for (const d of DOMAINS) {
    for (const t of d.topics) {
      out.push({ id: t.id, domain: d.name, nouns: t.nouns, pools: POOLS[d.name] });
    }
  }
  return out;
}

/**
 * 生成 `n` 条记忆
 *
 * 分配方式：先按话题轮转（保证每个话题都有代表），再补足余数。
 * 这样任意 `n` 下每个话题的条数都接近 `n / 话题数`，密度可预测。
 *
 * `topicLimit` 控制启用多少个话题（默认全用 60 个）：
 * - 60 个 → 强关联密度 1.67%（宽松）
 * - 20 个 → 强关联密度 5.0%（接近真实记忆系统）
 * - 12 个 → 8.3%（重度相关场景）
 */
function generate(n, seed = 20261112, topicLimit = 60) {
  const all = topics().slice(0, Math.max(1, Math.min(topicLimit, 60)));
  const rand = rng(seed);
  const memories = [];

  for (let i = 0; i < n; i++) {
    const t = all[i % all.length];
    const pick = (arr) => arr[Math.floor(rand() * arr.length)];
    // 三个不同的同话题名词：共享的名词越多，同话题余弦越高，
    // 与「只共享句式」的同领域句子才拉得开
    const shuffled = t.nouns.slice();
    for (let k = shuffled.length - 1; k > 0; k--) {
      const j = Math.floor(rand() * (k + 1));
      [shuffled[k], shuffled[j]] = [shuffled[j], shuffled[k]];
    }
    const [n1, n2, n3] = shuffled;
    const action = pick(halfPool(t.pools.actions, t.id));
    const plan = pick(halfPool(t.pools.plans, t.id));
    const effect = pick(halfPool(t.pools.effects, t.id));
    const tpl = pick(TEMPLATES);

    // 领域前缀：只靠名词区分时跨领域余弦能到 0.43——句式骨架和
    // 「变好了」类效果词被嵌入模型归到同一个语义区域。加一个领域锚点
    // 把不同领域的句子推远，代价是句子略生硬（测试语料不需要文采）。
    memories.push({
      text: tpl(action, n1, n2, n3, plan, effect),
      domain: t.domain,
      topic: t.id,
    });
  }
  return memories;
}

/**
 * 生成查询：每个话题一条，问的是「这个话题下最典型的那件事」
 *
 * 用名词 + 领域通用问法，不直接复述任何一条记忆的文本——
 * 否则测出来的是「字符串匹配」而不是「语义召回」。
 */
function queries(topicLimit = 60) {
  const qs = [];
  for (const t of topics().slice(0, Math.max(1, Math.min(topicLimit, 60)))) {
    for (let k = 0; k < 3; k++) {
      const noun = t.nouns[k % t.nouns.length];
      const other = t.nouns[(k + 2) % t.nouns.length];
      const forms = [
        `${noun}和${other}该怎么处理`,
        `${noun}这块有什么坑`,
        `${noun}和${other}的最佳做法是什么`,
      ];
      qs.push({ q: forms[k], topic: t.id, domain: t.domain, noun });
    }
  }
  return qs;
}

/** 建管道：同话题内连成链，同领域跨话题连弱边 */
function buildEdges(mems) {
  const a = [];
  const b = [];
  const w = [];
  const byTopic = new Map();
  mems.forEach((m, i) => {
    if (!byTopic.has(m.topic)) byTopic.set(m.topic, []);
    byTopic.get(m.topic).push(i);
  });

  // 同话题：每个球连前后各 2 个（环形），w 0.5~0.9
  for (const members of byTopic.values()) {
    const m = members.length;
    if (m < 2) continue;
    for (let j = 0; j < m; j++) {
      for (const step of [1, 2]) {
        const x = members[j];
        const y = members[(j + step) % m];
        if (x === y) continue;
        a.push(x);
        b.push(y);
        w.push(0.5 + ((j + step) % 5) * 0.1);
      }
    }
  }

  // 同领域跨话题：稀疏弱边，模拟「隐约的关联」
  const byDomain = new Map();
  mems.forEach((m, i) => {
    if (!byDomain.has(m.domain)) byDomain.set(m.domain, []);
    byDomain.get(m.domain).push(i);
  });
  for (const members of byDomain.values()) {
    for (let j = 0; j < members.length; j += 17) {
      const x = members[j];
      const y = members[(j + 53) % members.length];
      if (x === y) continue;
      a.push(x);
      b.push(y);
      w.push(0.1 + (j % 3) * 0.05);
    }
  }

  return { a, b, w };
}

/** 每个话题的期望条数（用于核对密度） */
function density(n) {
  const t = topics().length;
  return {
    topics: t,
    perTopic: +(n / t).toFixed(1),
    strongRatio: +(1 / t).toFixed(4),
    impressionRatio: +(1 / DOMAINS.length).toFixed(4),
  };
}

module.exports = { DOMAINS, POOLS, TEMPLATES, topics, generate, queries, buildEdges, density, halfPool };
