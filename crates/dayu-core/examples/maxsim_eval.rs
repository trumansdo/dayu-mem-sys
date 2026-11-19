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
use dayu_flow::lexical::Bm25Index;
use dayu_storage::TriviumStorage;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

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
];

/// 四种配置
#[derive(Clone, Copy)]
struct Variant {
    name: &'static str,
    lexical: bool,
    multivec: bool,
}

const VARIANTS: [Variant; 4] = [
    Variant { name: "纯余弦", lexical: false, multivec: false },
    Variant { name: "+词面", lexical: true, multivec: false },
    Variant { name: "+多向量", lexical: false, multivec: true },
    Variant { name: "+两者", lexical: true, multivec: true },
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
    c
}

fn ranked_ids(blocks: &[InjectionBlock]) -> Vec<BallId> {
    blocks
        .iter()
        .flat_map(|b| b.ball_ids.iter().copied())
        .collect()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("DAYU_GGUF_MODEL")
        .unwrap_or_else(|_| r"E:\data\.lmstudio\gpustack\bge-m3-GGUF\bge-m3-FP16.gguf".into());
    let colbert = std::env::var("DAYU_COLBERT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("weights"));

    eprintln!("[load] {model}");
    let dense = Arc::new(GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: None,
        ..Default::default()
    })?);
    let mv: Arc<dyn MultiVectorBackend> = Arc::new(GgufMultiVectorBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: Some(colbert),
        ..Default::default()
    })?);
    eprintln!("[dim] dense={} token={}", dense.dimension(), mv.token_dim());

    let tmp = std::env::temp_dir().join(format!("dayu_eval_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let store = TriviumStorage::with_dim(&tmp.to_string_lossy(), 1024)?;

    // 建库：开全部通道，这样球同时有 dense + 多向量 + 词面索引
    let mut seed_cfg = base_config();
    seed_cfg.multivec.enabled = true;
    seed_cfg.lexical.enabled = true;
    let seed_index = Arc::new(RwLock::new(Bm25Index::new()));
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

    let mut rows: Vec<(Variant, [Score; 3], Score)> = Vec::new();
    for v in VARIANTS {
        let mut cfg = base_config();
        cfg.lexical.enabled = v.lexical;
        cfg.multivec.enabled = v.multivec;

        let index = Arc::new(RwLock::new(Bm25Index::new()));
        if v.lexical {
            let mut g = index.write().unwrap();
            for (i, (text, _)) in MEMORY.iter().enumerate() {
                g.index(want_ids[i], text);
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
            // 必须直接看重排后的候选序列（`docs/19` §二）
            let starts = core.probe_starts(&store, q).await?;
            let ranked: Vec<BallId> = starts.iter().map(|(id, _)| *id).collect();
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

    println!("\n===== 总体（20 条查询，start_top_n=5）=====");
    println!("{:<10} {:>7} {:>7} {:>7}", "配置", "Top-1", "Top-3", "MRR");
    println!("{}", "-".repeat(36));
    for (v, _, all) in &rows {
        println!("{:<10} {}", v.name, all.report());
    }

    let names = ["A 语义改写(8)", "B 精确串(6)", "C 词级部分(6)"];
    for (ki, name) in names.iter().enumerate() {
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
