//! dayu-observability: 指标、日志、诊断规则
//!
//! 指标矩阵：流动层 / 管道层 / 结算层 / 注入层 / 存储层。
//!
//! - `traits` — MetricsRecorder trait（可替换后端）
//! - `mock` — MockMetricsRecorder（内存 push，测试断言）
//! - `tracing_recorder` — 生产实现，指标落 `logs/metrics.jsonl`
//! - `logging` — 日志与指标落盘初始化（按天轮转、自动清理）
//! - `diagnostics` — 诊断规则（纯函数，无副作用）

mod diagnostics;
mod logging;
mod mock;
mod tracing_recorder;
mod traits;

pub use diagnostics::{
    Diagnosis, DiagnosisSeverity, diagnose_loss_dominant, diagnose_loss_saturation, diagnose_supplement_weak,
};
pub use logging::{InitError, METRIC_TARGET, ObservabilityGuard, init};
pub use mock::{MetricEntry, MockMetricsRecorder};
pub use tracing_recorder::TracingMetricsRecorder;
pub use traits::MetricsRecorder;

// ============================================================
// 指标名称常量
// ============================================================

/// 流动触发率：每次 recall 是否成功触发流动
pub const METRIC_FLOW_TRIGGER_RATE: &str = "flow_trigger_rate";

/// 流动损失按管道粗细分桶
pub const METRIC_FLOW_LOSS_BY_PIPE_WEIGHT: &str = "flow_loss_by_pipe_weight";

/// 流动补充按管道粗细分桶
pub const METRIC_FLOW_SUPPLEMENT_BY_PIPE_WEIGHT: &str = "flow_supplement_by_pipe_weight";

/// 路径补充损失比（带 dominant 标签：loss | supplement）
pub const METRIC_PATH_SUPPLEMENT_LOSS_RATIO: &str = "path_supplement_loss_ratio";

/// 注入 token 使用量
pub const METRIC_INJECTION_TOKEN_USED: &str = "injection_token_used";

/// 点亮球数量
pub const METRIC_LIT_BALL_COUNT: &str = "lit_ball_count";

/// 被阻力挡住的管道数量
///
/// 与 `lit_ball_count` 对照看：两者之和反映「水走到了多少条边、其中多少条过不去」。
/// 没有这个量，就无法判断扩散停滞是「水不够」还是「压根没往外流」。
pub const METRIC_BLOCKED_PIPE_COUNT: &str = "blocked_pipe_count";

/// 结算强化球数量
pub const METRIC_REINFORCED_BALL_COUNT: &str = "reinforced_ball_count";

/// 结算强化管道数量
pub const METRIC_REINFORCED_PIPE_COUNT: &str = "reinforced_pipe_count";

/// 流动到达的最大深度（跳数）
///
/// 与 `lit_ball_count` 对照：点亮很多球但深度只有 1，说明水只在起始球周围打转、
/// 没沿管道扩散；深度很高但点亮很少，说明走了单条细长的联想链。
pub const METRIC_FLOW_DEPTH_REACHED: &str = "flow_depth_reached";

/// 新建管道的来源（标签 `source`：`new_ball` | `co_activation` | `offline`）
///
/// 如果 90% 来自 `new_ball`、共激活和离线补边几乎不触发，说明图结构在
/// 「新建时一次性定型」、缺少后续演化——这是判断「记忆网络是否真的在长」
/// 的唯一直接证据（`docs/01` 9.8）。
pub const METRIC_PIPE_CREATION_BY_SOURCE: &str = "pipe_creation_by_source";
/// 单轮 recall 耗时（毫秒）
pub const METRIC_RECALL_ELAPSED_MS: &str = "recall_elapsed_ms";
