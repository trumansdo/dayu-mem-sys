//! MaxSim + 词面召回效果评测（五层测试第 4/5 层）
//!
//! ```powershell
//! pwsh -NoProfile -File build.ps1 eval
//! ```
//!
//! # 评测设计
//!
//! 四配置 × 三类查询，**每类查询都踩在对应通道的强项上**：
//!
//! | 类别 | 特征 | 谁该赢 |
//! |:--|:--|:--|
//! | **A 语义改写** | 查询与目标措辞完全不同，干扰项语义远离 | dense（增强通道不该拖累） |
//! | **B 精确串** | 查询含低频串（`PG`/`502`/`HNSW`），干扰项共享上下文但缺这个串 | BM25 |
//! | **C 词级部分** | 查询是几个关键词的组合，干扰项只覆盖其中一个 | MaxSim |
//!
//! # 为什么这样能暴露差异
//!
//! 关键在**强干扰项**：B/C 类的干扰球与目标球共享大量上下文词，
//! 所以 dense 余弦极接近甚至更高。增强通道的价值正是把这种
//! 「整体语义相近但细节不同」的球区分开。
//!
//! # 指标
//!
//! - **Top-1 / Top-3**：注入块里排名
//! - **MRR**：目标球排名的倒数均值，对「排第 2 还是第 8」敏感
//! - **`start_top_n = 5`**：模拟真实注入（3–5 个球），不是全库返回

use dayu_core::DayuCore;
use dayu_domain::traits::{EmbeddingBackend, MultiVectorBackend};
use dayu_domain::types::*;
use dayu_embedding::{GgufConfig, GgufEmbeddingBackend, GgufMultiVectorBackend};
use dayu_lexical::LexicalStore;
use dayu_storage::TriviumStorage;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// 建一个内存词面索引。
///
/// `LexicalStore` 是落库实现，没有纯内存构造——`open_tempdir()` 把库文件
/// 放在临时目录，进程退出时随 `TempDir` 一起删。这里 `leak` 掉 `TempDir`：
/// example 是单次进程，不需要回收。
fn lexical_store() -> LexicalStore {
    let (store, dir) = LexicalStore::open_tempdir().expect("建临时词面索引失败");
    std::mem::forget(dir);
    store
}

/// 记忆库：`(文本, 标签)`
///
/// 每个陷阱对里，`*_DISTRACTOR` 是与目标共享上下文的强干扰。
const MEMORY: &[(&str, &str)] = &[
    // ---- 网络/运维 ----
    ("HTTP 502 是网关错误，说明上游服务返回了无效响应", "网络"),
    ("HTTP 504 是网关超时，说明上游服务没在时限内响应", "网络"), // 干扰 1
    ("PostgreSQL 的连接池默认上限是 100，超过会排队", "数据库"),
    ("MySQL 的连接池默认上限是 151，超过会报错", "数据库"), // 干扰 2
    ("TLS 1.3 把握手往返从 2-RTT 降到 1-RTT", "网络"),
    ("TLS 1.2 需要两次往返才能完成握手", "网络"), // 干扰 3
    ("Kubernetes 的 liveness probe 失败会重启容器", "运维"),
    ("Kubernetes 的 readiness probe 失败会摘除流量", "运维"), // 干扰 4
    ("Nginx 的 worker_processes 建议设为 CPU 核数", "运维"),
    ("Nginx 的 worker_connections 决定单进程最大连接数", "运维"), // 干扰 5
    ("gRPC 用 HTTP/2 多路复用，避免队头阻塞", "网络"),
    ("REST 用 HTTP/1.1 短连接，会有队头阻塞", "网络"), // 干扰 6
    // ---- 数据库/缓存 ----
    ("数据库的 MVCC 用版本链实现读不阻塞写", "数据库"),
    ("数据库的行锁在读已提交隔离级别下会阻塞写", "数据库"), // 干扰 7
    ("缓存穿透可以用布隆过滤器挡住不存在的 key", "缓存"),
    ("缓存雪崩要靠随机过期时间打散失效时刻", "缓存"), // 干扰 8
    ("Redis 的 RDB 持久化会 fork 子进程做快照", "数据库"),
    ("Redis 的 AOF 持久化靠追加日志保证不丢数据", "数据库"), // 干扰 9
    ("向量数据库的 HNSW 索引用多层图加速近邻搜索", "检索"),
    ("向量数据库的 IVF 索引用聚类分桶减少比较次数", "检索"), // 干扰 10
    // ---- 分布式 ----
    ("熔断器有三种状态：关闭、打开、半开", "分布式"),
    ("熔断器打开后直接拒绝请求，不再访问下游", "分布式"), // 干扰 11
    ("限流算法有令牌桶和漏桶两种", "分布式"),
    ("令牌桶允许突发流量，按固定速率补充令牌", "分布式"), // 干扰 12
    ("CAP 定理说一致性、可用性、分区容错不可兼得", "分布式"),
    ("BASE 理论用最终一致性换取可用性", "分布式"), // 干扰 13
    ("消息队列的至少一次投递需要消费端幂等", "分布式"),
    ("消息队列的至多一次投递可能丢消息但不会重复", "分布式"), // 干扰 14
    ("分布式追踪用 trace_id 串联跨服务调用", "分布式"),
    ("分布式锁用租约续期避免持有者崩溃后死锁", "分布式"), // 干扰 15
    // ---- 算法/语言 ----
    ("二分查找要求数组有序，时间复杂度 O(log n)", "算法"),
    ("归并排序要求额外空间，时间复杂度 O(n log n)", "算法"), // 干扰 16
    ("动态规划的关键是找到最优子结构", "算法"),
    ("贪心算法要求问题具备贪心选择性质", "算法"), // 干扰 17
    ("Rust 的借用检查器在编译期阻止数据竞争", "Rust"),
    ("Rust 的生命周期标注让编译器验证引用有效性", "Rust"), // 干扰 18
    ("tokio 的 spawn_blocking 适合放 CPU 密集任务", "Rust"),
    ("tokio 的 spawn 适合放 IO 密集的异步任务", "Rust"), // 干扰 19
    ("契约测试保证服务提供方和消费方的接口一致", "测试"),
    ("集成测试验证多个模块协同工作的行为", "测试"), // 干扰 20
    // ---- 中医/历史 ----
    ("《伤寒论》第 12 条讲太阳中风，用桂枝汤", "中医"),
    ("《伤寒论》第 35 条讲太阳伤寒，用麻黄汤", "中医"), // 干扰 21
    ("《本草备要》记载甘草能调和诸药", "中医"),
    ("《本草备要》记载人参能大补元气", "中医"), // 干扰 22
    ("《黄帝内经》说上工治未病", "中医"),
    ("《难经》提出望闻问切四诊法", "中医"), // 干扰 23
    ("中医认为脾主运化，脾虚则水湿内停", "中医"),
    ("中医认为胃主受纳，腐熟水谷", "中医"), // 干扰 24
    ("中医的五行学说把脏腑对应到木火土金水", "中医"),
    ("中医的经络学说把人体连成十二正经", "中医"), // 干扰 25
    ("大禹治水讲究疏导而非堵塞", "历史"),
    ("李冰修都江堰用鱼嘴分水、飞沙堰排沙", "历史"), // 干扰 26
    ("记忆的遗忘曲线遵循指数衰减，与访问间隔有关", "记忆"),
    ("记忆宫殿是一种古老的记忆术，靠空间联想", "记忆"), // 干扰 27
    ("BM25 用 IDF 加权，低频词权重更高", "检索"),
    ("TF-IDF 只考虑词频和逆文档频率，没有长度归一化", "检索"), // 干扰 28
    ("ColBERT 用 MaxSim 做延迟交互，比双塔更精确", "检索"),
    ("双塔模型把查询和文档分别编码成单向量再算余弦", "检索"), // 干扰 29
    // ---- 扩充：安全/网络 ----
    ("CSRF 利用浏览器自动携带 Cookie 的特性伪造请求", "安全"),
    ("XSS 把脚本注入页面，在受害者浏览器里执行", "安全"), // 干扰 30
    ("SQL 注入靠拼接字符串绕过语义边界", "安全"),
    ("命令注入把用户输入拼进 shell 命令", "安全"), // 干扰 31
    ("JWT 的签名保证载荷不被篡改，但不加密", "安全"),
    ("JWE 对载荷加密，签名不是必须的", "安全"), // 干扰 32
    ("OAuth2 的授权码模式把令牌换发放在后端", "安全"),
    ("OAuth2 的隐式模式把令牌直接返回给浏览器", "安全"), // 干扰 33
    // ---- 扩充：前端/浏览器 ----
    ("重排会重新计算元素位置，代价高于重绘", "前端"),
    ("重绘只更新像素，不改变布局", "前端"), // 干扰 34
    ("防抖在停止触发后才执行一次", "前端"),
    ("节流保证固定间隔内最多执行一次", "前端"), // 干扰 35
    ("localStorage 同步阻塞且容量约 5MB", "前端"),
    ("IndexedDB 异步且容量大得多", "前端"), // 干扰 36
    ("Cookie 会随每次请求自动发送", "前端"),
    ("SessionStorage 只在当前标签页生命周期内有效", "前端"), // 干扰 37
    // ---- 扩充：构建/依赖 ----
    ("语义化版本的次版本号递增表示向后兼容的新功能", "构建"),
    ("语义化版本的主版本号递增表示不兼容的变更", "构建"), // 干扰 38
    ("锁文件固定依赖树的精确版本，保证可复现", "构建"),
    ("依赖范围用波浪号只允许补丁号浮动", "构建"), // 干扰 39
    ("增量编译靠指纹判断哪些单元需要重编", "构建"),
    ("并行编译把独立单元分发到多个进程", "构建"), // 干扰 40
    // ---- 扩充：数据库事务 ----
    ("可重复读隔离级别下，快照读看不到别的事务的提交", "数据库"),
    ("读已提交隔离级别下，每次读都能看到最新提交", "数据库"), // 干扰 41
    ("幻读是指同一范围两次查询返回的行数不同", "数据库"),
    ("不可重复读是指同一行两次读到的值不同", "数据库"), // 干扰 42
    ("两阶段提交靠协调者收集所有参与者的准备结果", "分布式"),
    ("三阶段提交在两阶段前加了一个预提交阶段降低阻塞", "分布式"), // 干扰 43
    ("B+ 树把数据放在叶子节点，范围扫描只需遍历叶子层", "数据库"),
    ("LSM 树把随机写变成顺序写，靠后台合并整理", "数据库"), // 干扰 44
    // ---- 扩充：观测/运维 ----
    ("P99 延迟反映长尾用户体验，均值会掩盖长尾", "运维"),
    ("吞吐量反映单位时间能处理多少请求", "运维"), // 干扰 45
    ("日志是离散事件的记录，适合事后排查", "运维"),
    ("指标是聚合的数值时间序列，适合告警", "运维"), // 干扰 46
    ("链路追踪记录一次请求在各服务间的耗时分布", "运维"),
    ("火焰图按调用栈聚合采样，定位热点函数", "运维"), // 干扰 47
    // ---- 扩充：并发/内存 ----
    ("互斥锁保证同一时刻只有一个线程进入临界区", "并发"),
    ("读写锁允许多个读者并发，写者独占", "并发"), // 干扰 48
    ("无锁队列靠原子操作和内存序保证正确性", "并发"),
    ("通道用消息传递代替共享内存，避免数据竞争", "并发"), // 干扰 49
    ("栈内存随函数返回自动释放，分配代价低", "内存"),
    ("堆内存需要显式或垃圾回收释放，分配代价高", "内存"), // 干扰 50
    ("内存泄漏是分配后失去引用，无法再释放", "内存"),
    ("内存碎片是空闲块太小无法满足大分配", "内存"), // 干扰 51
    // ---- 扩充：中医典籍 ----
    ("《黄帝内经·素问》说正气存内，邪不可干", "中医"),
    ("《黄帝内经·灵枢》说邪之所凑，其气必虚", "中医"), // 干扰 52
    ("《神农本草经》把药分上中下三品", "中医"),
    ("《神农本草经》记载大黄主下瘀血、荡涤肠胃", "中医"), // 干扰 53
    ("《伤寒论》小柴胡汤主治少阳病，症见往来寒热", "中医"),
    ("《伤寒论》大柴胡汤主治少阳阳明合病，兼有便秘", "中医"), // 干扰 54
    ("《金匮要略》说见肝之病，知肝传脾，当先实脾", "中医"),
    ("《金匮要略》治水气病分风水、皮水、正水、石水", "中医"), // 干扰 55
    ("《难经》说望而知之谓之神", "中医"),
    ("《脉经》把脉象归纳为二十四种", "中医"), // 干扰 56
    // ---- 扩充：检索/记忆 ----
    ("倒排索引把词映射到文档列表，支撑关键词检索", "检索"),
    ("正排索引按文档存字段，支撑过滤与排序", "检索"), // 干扰 57
    ("向量检索用近似最近邻换取速度，召回率不是 100%", "检索"),
    ("精确最近邻保证结果正确，但复杂度随规模线性上升", "检索"), // 干扰 58
    ("工作记忆容量有限，约四个组块", "记忆"),
    ("长期记忆靠巩固从海马体转移到皮层", "记忆"), // 干扰 59
    ("间隔重复在遗忘临界点复习，效率最高", "记忆"),
    ("集中练习短期见效快，但遗忘也快", "记忆"), // 干扰 60
];

/// 查询类别
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A：语义改写，dense 的主场
    Paraphrase,
    /// B：精确串，BM25 的主场
    ExactTerm,
    /// C：词级部分匹配，MaxSim 的主场
    PartialTerm,
}

/// `(查询, 期望命中下标, 类别)`
const QUERIES: &[(&str, usize, Kind)] = &[
    // ---- A 类：语义改写（dense 应该赢）----
    ("久了为什么就记不住", 52, Kind::Paraphrase),
    ("怎么让缓存里不存在的 key 不打到数据库", 14, Kind::Paraphrase),
    ("多个服务之间怎么串起一次请求的调用链", 28, Kind::Paraphrase),
    ("MVCC 怎么做到读写不互相阻塞", 12, Kind::Paraphrase),
    ("熔断器有哪几种状态", 20, Kind::Paraphrase),
    ("服务提供方和消费方的接口怎么保证一致", 38, Kind::Paraphrase),
    ("编译器怎么发现并发写冲突", 34, Kind::Paraphrase),
    ("治水该堵还是该疏", 50, Kind::Paraphrase),
    // ---- B 类：精确串（BM25 应该赢）----
    ("PG 最大连接数", 2, Kind::ExactTerm),
    ("网关 502 什么意思", 0, Kind::ExactTerm),
    ("HNSW 怎么加速", 18, Kind::ExactTerm),
    ("TLS 1.3 握手几次", 4, Kind::ExactTerm),
    ("MVCC 怎么实现", 12, Kind::ExactTerm),
    ("nginx worker_connections", 9, Kind::ExactTerm),
    // ---- C 类：词级部分匹配（MaxSim 应该赢）----
    ("令牌桶 漏桶 区别", 22, Kind::PartialTerm),
    ("熔断 半开 状态转换", 20, Kind::PartialTerm),
    ("桂枝汤 太阳中风", 40, Kind::PartialTerm),
    ("甘草 调和诸药", 42, Kind::PartialTerm),
    ("脾 运化 水湿", 46, Kind::PartialTerm),
    ("上工 治未病", 44, Kind::PartialTerm),
    // ============ 扩充：A 类（语义改写，口语化，词面不重叠）============
    ("浏览器怎么自动带着登录凭证去请求别的站点", 58, Kind::Paraphrase),
    ("别人写的脚本怎么在我的页面上跑起来", 59, Kind::Paraphrase),
    ("用户输入怎么把数据库查询语句改掉", 60, Kind::Paraphrase),
    ("令牌里的内容能被改吗", 62, Kind::Paraphrase),
    ("后端拿着授权码去换令牌的流程叫什么", 64, Kind::Paraphrase),
    ("改元素大小为什么会拖慢页面", 66, Kind::Paraphrase),
    ("连续输入时怎么只发最后一次请求", 68, Kind::Paraphrase),
    ("浏览器里能存很多数据而且不阻塞界面", 71, Kind::Paraphrase),
    ("版本号哪一位变了说明老代码要改", 75, Kind::Paraphrase),
    ("为什么每个人装出来的依赖版本都一样", 76, Kind::Paraphrase),
    ("怎么只重新编译改过的那部分", 78, Kind::Paraphrase),
    ("同一个事务里反复读同一行会变吗", 80, Kind::Paraphrase),
    ("两次查同一个范围行数不一样叫什么", 82, Kind::Paraphrase),
    ("分布式事务怎么保证大家要么都成功", 84, Kind::Paraphrase),
    ("范围查询为什么只扫叶子就够了", 86, Kind::Paraphrase),
    ("平均值看不出长尾问题该看什么", 88, Kind::Paraphrase),
    ("一次请求在各个服务花了多久怎么查", 92, Kind::Paraphrase),
    ("多个线程同时改一个变量怎么防", 94, Kind::Paraphrase),
    ("函数返回后局部变量怎么回收", 98, Kind::Paraphrase),
    ("分配了却再也释放不掉叫什么", 100, Kind::Paraphrase),
    ("身体底子好就不容易染病怎么说", 102, Kind::Paraphrase),
    ("药材按好坏分几等", 104, Kind::Paraphrase),
    ("肝有病要先顾着脾是什么道理", 108, Kind::Paraphrase),
    ("关键词怎么快速找到包含它的文档", 112, Kind::Paraphrase),
    ("脑子里同时能装几件事", 116, Kind::Paraphrase),
    // ============ 扩充：A2 类（极端改写，几乎无实词重叠）============
    ("东西放久了就找不着了", 52, Kind::Paraphrase),
    ("请求全挤在同一个瞬间到期", 15, Kind::Paraphrase),
    ("怎么让坏掉的服务不再被调用", 21, Kind::Paraphrase),
    ("两拨人同时改同一行数据怎么办", 13, Kind::Paraphrase),
    ("数据落在磁盘上的两种做法", 16, Kind::Paraphrase),
    ("怎么写代码让编译器帮你抓并发写", 34, Kind::Paraphrase),
    ("接口两边怎么对齐才不吵架", 38, Kind::Paraphrase),
    ("三个愿望只能挑两个", 24, Kind::Paraphrase),
    ("消息重了怎么办", 26, Kind::Paraphrase),
    ("把请求的路径串成一条线", 28, Kind::Paraphrase),
    ("排序为什么要额外的地方", 31, Kind::Paraphrase),
    ("一步步往前推的最优解怎么找", 32, Kind::Paraphrase),
    ("水该往哪流", 50, Kind::Paraphrase),
    ("拿哪味药把整张方子拢住", 42, Kind::Paraphrase),
    ("吃什么把元气补回来", 43, Kind::Paraphrase),
    ("湿气停在身上是哪个脏腑的事", 46, Kind::Paraphrase),
    ("不好的词权重反而高", 54, Kind::Paraphrase),
    ("一个词一个人一个词一个人地比", 56, Kind::Paraphrase),
    ("页面元素挪位置和只换颜色哪个贵", 66, Kind::Paraphrase),
    ("反复读写同一行，别人提交的看不看得见", 80, Kind::Paraphrase),
    ("写磁盘变成顺着写", 87, Kind::Paraphrase),
    ("一次请求在几个服务间串起来看耗时", 92, Kind::Paraphrase),
    ("东西借出去忘了还", 100, Kind::Paraphrase),
    ("复习卡在快忘的那一下", 118, Kind::Paraphrase),
    ("肝的病会传给谁", 108, Kind::Paraphrase),
    // ============ 扩充：B 类（精确串，BM25 应该赢）============
    ("CSRF token 怎么防", 58, Kind::ExactTerm),
    ("XSS 和 CSRF 区别", 59, Kind::ExactTerm),
    ("JWT 加密吗", 62, Kind::ExactTerm),
    ("OAuth2 implicit 有什么问题", 65, Kind::ExactTerm),
    ("localStorage 5MB", 70, Kind::ExactTerm),
    ("IndexedDB 异步", 71, Kind::ExactTerm),
    ("semver major 变更", 75, Kind::ExactTerm),
    ("lockfile 作用", 76, Kind::ExactTerm),
    ("LSM 合并", 87, Kind::ExactTerm),
    ("B+ 树 叶子节点", 86, Kind::ExactTerm),
    ("P99 长尾", 88, Kind::ExactTerm),
    ("火焰图 采样", 93, Kind::ExactTerm),
    ("读写锁 独占", 95, Kind::ExactTerm),
    ("无锁队列 内存序", 96, Kind::ExactTerm),
    ("堆内存 碎片", 101, Kind::ExactTerm),
    ("正气存内 邪不可干", 102, Kind::ExactTerm),
    ("神农本草经 上中下三品", 104, Kind::ExactTerm),
    ("小柴胡汤 往来寒热", 106, Kind::ExactTerm),
    ("大柴胡汤 便秘", 107, Kind::ExactTerm),
    ("见肝之病 实脾", 108, Kind::ExactTerm),
    ("脉经 二十四种", 111, Kind::ExactTerm),
    ("倒排索引 文档列表", 112, Kind::ExactTerm),
    ("工作记忆 组块", 116, Kind::ExactTerm),
    ("间隔重复 遗忘临界", 118, Kind::ExactTerm),
    ("三阶段提交 预提交", 85, Kind::ExactTerm),
    // ============ 扩充：C 类（词级部分匹配，MaxSim 应该赢）============
    ("防抖 节流 区别", 68, Kind::PartialTerm),
    ("重排 重绘 代价", 66, Kind::PartialTerm),
    ("Cookie SessionStorage 生命周期", 73, Kind::PartialTerm),
    ("增量编译 指纹", 78, Kind::PartialTerm),
    ("幻读 不可重复读 区别", 82, Kind::PartialTerm),
    ("两阶段 三阶段 提交 阻塞", 84, Kind::PartialTerm),
    ("日志 指标 告警", 91, Kind::PartialTerm),
    ("互斥锁 读写锁 并发", 95, Kind::PartialTerm),
    ("内存泄漏 碎片 区别", 100, Kind::PartialTerm),
    ("栈 堆 分配代价", 98, Kind::PartialTerm),
    ("小柴胡汤 大柴胡汤 少阳", 106, Kind::PartialTerm),
    ("正气 邪气 虚实", 102, Kind::PartialTerm),
    ("倒排 正排 索引", 113, Kind::PartialTerm),
    ("向量检索 召回率 近似", 114, Kind::PartialTerm),
    ("工作记忆 长期记忆 巩固", 117, Kind::PartialTerm),
    ("语义化版本 主版本 次版本", 74, Kind::PartialTerm),
    ("JWT JWE 签名 加密", 62, Kind::PartialTerm),
    ("OAuth2 授权码 隐式 令牌", 64, Kind::PartialTerm),
    ("P99 吞吐量 延迟", 89, Kind::PartialTerm),
    ("链路追踪 火焰图 排查", 92, Kind::PartialTerm),
    ("LSM B+树 写放大", 87, Kind::PartialTerm),
    ("锁文件 依赖范围 可复现", 77, Kind::PartialTerm),
    ("间隔重复 集中练习 遗忘", 119, Kind::PartialTerm),
    ("望闻问切 四诊", 110, Kind::PartialTerm),
    ("金匮要略 水气病 风水", 109, Kind::PartialTerm),
];

/// 四种配置
#[derive(Clone, Copy)]
struct Variant {
    name: &'static str,
    lexical: bool,
    multivec: bool,
    /// 是否在 `probe_starts` 之后对 Top-K 做 cross-encoder 重排
    rerank: bool,
}

const VARIANTS: [Variant; 5] = [
    Variant { name: "纯余弦", lexical: false, multivec: false, rerank: false },
    Variant { name: "+词面", lexical: true, multivec: false, rerank: false },
    Variant { name: "+多向量", lexical: false, multivec: true, rerank: false },
    Variant { name: "+两者", lexical: true, multivec: true, rerank: false },
    // 只在 DAYU_RERANK=1 时跑：加载 639 MB 模型 + 每题 20 次前向
    Variant { name: "+rerank", lexical: true, multivec: false, rerank: true },
];

struct Score {
    top1: usize,
    top3: usize,
    rr_sum: f64,
    n: usize,
}

impl Score {
    fn new() -> Self {
        Self { top1: 0, top3: 0, rr_sum: 0.0, n: 0 }
    }

    fn add(&mut self, ranked: &[BallId], want: BallId) -> bool {
        self.n += 1;
        let top1 = ranked.first() == Some(&want);
        if top1 {
            self.top1 += 1;
        }
        if ranked.iter().take(3).any(|&x| x == want) {
            self.top3 += 1;
        }
        if let Some(pos) = ranked.iter().position(|&x| x == want) {
            self.rr_sum += 1.0 / (pos + 1) as f64;
        }
        top1
    }

    fn report(&self) -> String {
        let n = self.n.max(1) as f64;
        format!(
            "{:>5.1}% {:>5.1}% {:>6.3}",
            self.top1 as f64 / n * 100.0,
            self.top3 as f64 / n * 100.0,
            self.rr_sum / n
        )
    }
}

fn base_config() -> Config {
    let mut c = Config::default();
    c.embedding_dim = Some(1024);
    c.start_ball_threshold = 0.0;
    c.start_ball_relative_threshold = 0.0;
    // 模拟真实注入：只看前 5 个候选
    c.start_top_n = std::env::var("DAYU_TOP_N").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    c.create.new_pipe_top_k = 0;
    c.create.size_init_min = 1.0;
    c.merge.write_enabled = false;
    // 允许用环境变量扫描参数空间
    if let Ok(v) = std::env::var("DAYU_MV_BETA") {
        if let Ok(x) = v.parse() {
            c.multivec.beta = x;
        }
    }
    if let Ok(v) = std::env::var("DAYU_MV_BIAS") {
        if let Ok(x) = v.parse() {
            c.multivec.bias = x;
        }
    }
    if let Ok(v) = std::env::var("DAYU_LEX_BETA") {
        if let Ok(x) = v.parse() {
            c.lexical.beta = x;
        }
    }
    if let Ok(v) = std::env::var("DAYU_LEX_BIAS") {
        if let Ok(x) = v.parse() {
            c.lexical.bias = x;
        }
    }
    // 去重阈值：`0` 关闭。重排后顺序变化会被贪心去重放大成
    // 「正确球被当重复丢掉」，诊断时先关掉它才能看到通道本身的排序。
    if let Ok(v) = std::env::var("DAYU_DEDUPE") {
        if let Ok(x) = v.parse() {
            c.start_dedupe_threshold = x;
        }
    }
    c
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("DAYU_GGUF_MODEL")
        .unwrap_or_else(|_| r"E:\data\.lmstudio\gpustack\bge-m3-GGUF\bge-m3-FP16.gguf".into());
    let colbert = std::env::var("DAYU_COLBERT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("test/data/weights"));

    eprintln!("[load] {model}");
    let dense = Arc::new(GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: None,
        ..Default::default()
    })?);
    // `max_tokens` 决定每球保留多少 token 向量。32 是存储预算下的默认值，
    // 但它同时是 MaxSim 的召回上限——关键 token 落在第 33 位之后就永远拿不到。
    // 用环境变量扫，判断「MaxSim 无效」是方案问题还是截断问题。
    let mv_max_tokens = std::env::var("DAYU_MV_MAX_TOKENS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(32);
    let mv: Arc<dyn MultiVectorBackend> = Arc::new(GgufMultiVectorBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: Some(colbert),
        max_tokens: mv_max_tokens,
        ..Default::default()
    })?);
    eprintln!(
        "[dim] dense={} token={} max_tokens={mv_max_tokens}",
        dense.dimension(),
        mv.token_dim()
    );

    let tmp = std::env::temp_dir().join(format!("dayu_eval_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let store = TriviumStorage::with_dim(&tmp.to_string_lossy(), 1024)?;

    // 建库：开全部通道，这样球同时有 dense + 多向量 + 词面索引
    let mut seed_cfg = base_config();
    seed_cfg.multivec.enabled = true;
    seed_cfg.lexical.enabled = true;
    let seed_index = Arc::new(RwLock::new(lexical_store()));
    let seeder = DayuCore::new(
        Arc::new(seed_cfg),
        Arc::clone(&dense) as Arc<dyn EmbeddingBackend>,
    )?
    .with_multivec(Arc::clone(&mv))
    .with_lexical(Arc::clone(&seed_index));

    let mut want_ids = Vec::with_capacity(MEMORY.len());
    for (text, _) in MEMORY {
        want_ids.push(
            seeder
                .create_ball(&store, text, &dense.embed(text).await?)
                .await?,
        );
    }
    eprintln!("[seed] {} 个球", want_ids.len());

    // cross-encoder 重排（可选，`DAYU_RERANK=1` 才加载 639 MB 模型）
    let reranker: Option<Arc<dayu_embedding::GgufRerankBackend>> =
        if std::env::var("DAYU_RERANK").is_ok() {
            let cfg = dayu_embedding::RerankConfig {
                model_path: PathBuf::from(std::env::var("DAYU_RERANK_MODEL").unwrap_or_else(
                    |_| {
                        r"E:\data\.lmstudio\ggml-org\Qwen3-Reranker-0.6B-Q8_0-GGUF\qwen3-reranker-0.6b-q8_0.gguf"
                            .into()
                    },
                )),
                ..Default::default()
            };
            eprintln!("[rerank] 加载 {}", cfg.model_path.display());
            Some(Arc::new(dayu_embedding::GgufRerankBackend::new(cfg)?))
        } else {
            None
        };

    let mut rows: Vec<(Variant, [Score; 3], Score)> = Vec::new();
    for v in VARIANTS {
        if v.rerank && reranker.is_none() {
            continue;
        }
        let mut cfg = base_config();
        cfg.lexical.enabled = v.lexical;
        cfg.multivec.enabled = v.multivec;

        let index = Arc::new(RwLock::new(lexical_store()));
        if v.lexical {
            let mut g = index.write().unwrap();
            for (i, (text, _)) in MEMORY.iter().enumerate() {
                g.upsert_ball(want_ids[i], text).expect("写词面索引失败");
            }
        }

        let mut core = DayuCore::new(Arc::new(cfg), Arc::clone(&dense) as Arc<dyn EmbeddingBackend>)?;
        if v.lexical {
            core = core.with_lexical(Arc::clone(&index));
        }
        if v.multivec {
            core = core.with_multivec(Arc::clone(&mv));
        }

        let mut by_kind = [Score::new(), Score::new(), Score::new()];
        let mut all = Score::new();
        let verbose = std::env::var("DAYU_EVAL_VERBOSE").is_ok();
        for (q, want_idx, kind) in QUERIES {
            // 用 probe_starts 而不是 recall：起始球排序效应会被扩散掩盖，
            // 必须直接看重排后的候选序列（`docs/37` §二）
            let starts = core.probe_starts(&store, q).await?;
            let mut ranked: Vec<BallId> = starts.iter().map(|(id, _)| *id).collect();

            // cross-encoder 重排：对前 K 个候选逐对打分，按分数重排；
            // K 之外的候选保持原序接在后面。
            if let Some(rk) = reranker.as_ref() {
                let k_env: usize = std::env::var("DAYU_RERANK_K")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(5);
                let k = k_env;
                let head: Vec<BallId> = ranked.iter().take(k).copied().collect();
                if head.len() > 1 {
                    let docs: Vec<&str> = head
                        .iter()
                        .map(|id| {
                            let idx = want_ids.iter().position(|x| x == id).unwrap_or(0);
                            MEMORY[idx].0
                        })
                        .collect();
                    let scores = rk.score_batch(q, &docs)?;
                    let mut pairs: Vec<(BallId, f32)> =
                        head.iter().copied().zip(scores).collect();
                    pairs.sort_by(|a, b| {
                        b.1.partial_cmp(&a.1)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    let tail = ranked.iter().skip(k).copied();
                    ranked = pairs.into_iter().map(|(id, _)| id).chain(tail).collect();
                }
            }
            let want = want_ids[*want_idx];
            let top1 = all.add(&ranked, want);
            let ki = match kind {
                Kind::Paraphrase => 0,
                Kind::ExactTerm => 1,
                Kind::PartialTerm => 2,
            };
            by_kind[ki].add(&ranked, want);
            if verbose && !top1 {
                let pos = ranked.iter().position(|&x| x == want);
                let got = ranked
                    .iter()
                    .take(3)
                    .map(|id| {
                        let idx = want_ids.iter().position(|x| x == id).unwrap_or(999);
                        format!("[{idx}] {}", &MEMORY[idx].0.chars().take(18).collect::<String>())
                    })
                    .collect::<Vec<_>>()
                    .join(" | ");
                eprintln!(
                    "  MISS {:?} q={q:?} want=[{want_idx}] rank={pos:?}\n       got: {got}",
                    v.name
                );
            }
        }
        rows.push((v, by_kind, all));
        eprintln!("[done] {}", v.name);
    }

    println!("\n===== 总体（{} 条查询）=====", QUERIES.len());
    println!("{:<10} {:>7} {:>7} {:>7}", "配置", "Top-1", "Top-3", "MRR");
    println!("{}", "-".repeat(36));
    for (v, _, all) in &rows {
        println!("{:<10} {}", v.name, all.report());
    }

    let kinds = [Kind::Paraphrase, Kind::ExactTerm, Kind::PartialTerm];
    let labels = ["A 语义改写", "B 精确串", "C 词级部分"];
    for (ki, kind) in kinds.iter().enumerate() {
        let cnt = QUERIES.iter().filter(|q| q.2 == *kind).count();
        let name = format!("{} ({cnt})", labels[ki]);
        println!("\n===== {name} =====");
        println!("{:<10} {:>7} {:>7} {:>7}", "配置", "Top-1", "Top-3", "MRR");
        println!("{}", "-".repeat(36));
        for (v, by_kind, _) in &rows {
            println!("{:<10} {}", v.name, by_kind[ki].report());
        }
    }

    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}
