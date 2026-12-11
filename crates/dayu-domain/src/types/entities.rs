//! 结构体：核心数据模型

use super::enums::*;
use super::ids::*;
use serde::{Deserialize, Serialize};

/// 球（记忆节点）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ball {
    pub id: BallId,
    /// 语义嵌入向量（EMA 更新）
    pub embedding: Vec<f32>,
    /// 球大小（记忆强度）
    pub ball_stored_size: f64,
    /// 球大小饱和上限
    pub ball_size_ceiling: f64,
    /// 内容列表
    pub content_list: Vec<Content>,
    /// 内容列表上限
    pub content_list_max: usize,
    /// 最后注水时间
    pub last_watered: chrono::DateTime<chrono::Utc>,
    /// 记忆稳定度 S（天）：衰减时间常数，强化时饱和增长（docs/03 §2.3）
    #[serde(default = "default_ball_stability")]
    pub ball_stability: f64,
    /// 被点亮次数
    pub lit_count: u64,
    /// 球状态
    pub status: BallStatus,
    /// 领域标签（可空）
    pub domain: Option<String>,
    /// 创建时间
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// schema 版本
    pub schema_version: u32,
    /// 写版本号（并发控制，`docs/01` 条目 4.1）
    ///
    /// 写版本号，每次落库写入 +1。
    ///
    /// **当前无读取方**。早期设计里它是并发控制的基础：结算事务 commit 时
    /// 比对「读快照时的 revision」与「锁内读到的最新 revision」，不一致就
    /// 基于最新值重算增量。该方案未实现，被更简单的做法取代——写入侧
    /// 不读旧值（`add_ball_water` 只累加 delta），commit 持锁后统一算基线，
    /// 并发事务顺序无关，不存在需要检测的冲突。详见 `docs/07` §3.5。
    ///
    /// 保留字段是为了不动十几处 `revision: 0` 的构造点。
    #[serde(default)]
    pub revision: u64,
}

/// 球结算参数（`docs/01` 条目 2.3 / 2.4）
///
/// 从 `Config` 转换一次，结算与物化共用，避免存储层依赖配置类型。
#[derive(Clone, Copy, Debug)]
pub struct WaterParams {
    /// 饱和增长指数：`room^gamma`，1 为线性递减，越小越早饱和
    pub size_gamma: f64,
    /// S 自身的时间衰减常数（天），`<= 0` 表示不衰减
    pub s_decay_days: f64,
    /// S 上限
    pub s_max: f64,
    /// S 增长曲线的半饱和常数
    pub s_k: f64,
}

impl Default for WaterParams {
    fn default() -> Self {
        Self {
            size_gamma: 1.0,
            s_decay_days: 365.0,
            s_max: 30.0,
            s_k: 1.0,
        }
    }
}

impl From<&crate::types::config::Config> for WaterParams {
    fn from(c: &crate::types::config::Config) -> Self {
        Self {
            size_gamma: c.size_saturation_gamma,
            s_decay_days: c.ball_stability_decay_days,
            s_max: c.ball_stability_max,
            s_k: c.ball_stability_k,
        }
    }
}

/// 球的字段级补丁（**不存最终值，只存变化量**）
///
/// 为什么不能直接存算好的 `Ball`：`size_new = base_eff + delta × room^gamma`
/// 里的 `base_eff` 和 `room` 都基于「读快照那一刻」的旧值。一旦把它压成
/// 一个数字写进 dirty map，就再也拆不出「加了多少水」——两个并发结算
/// 各写各的最终值，后提交的覆盖先提交的，丢更新。
///
/// 只存变化量，`commit` 持锁后再读最新值、用最新的 `room` 算一次，
/// 两次强化的水就都能落下（`docs/01` 条目 4.1「有冲突重读涉及球重算增量」）。
#[derive(Clone, Debug, Default)]
pub struct BallPatch {
    /// 累加的水量（不含 `room` 因子）
    pub raw_size: f64,
    /// 累加的稳定化水量（只有强化球才累加）
    pub raw_stability: f64,
    /// 点亮次数增量
    pub lit_delta: u64,
    /// 点亮次数封顶
    pub lit_cap: u64,
    /// 状态覆盖（LWW）
    pub status: Option<BallStatus>,
    /// 注水时间（取 max，不能 LWW——倒退会让 idle 变大、多衰减一次）
    pub watered_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl BallPatch {
    pub fn is_empty(&self) -> bool {
        self.raw_size == 0.0
            && self.raw_stability == 0.0
            && self.lit_delta == 0
            && self.status.is_none()
            && self.watered_at.is_none()
    }
}

/// 管道的字段级补丁
#[derive(Clone, Debug, Default)]
pub struct PipePatch {
    /// 端点 A（无向管道，a < b）：按 id 反查边时必须知道两端
    pub a: Option<BallId>,
    /// 端点 B
    pub b: Option<BallId>,
    /// 累加的粗细增量
    pub raw_weight: f64,
    /// 粗细上限
    pub weight_ceiling: f64,
    /// 本次被阻挡次数
    pub blocked_delta: u32,
    /// 阻挡次数封顶
    pub blocked_cap: u32,
    /// 阻挡次数衰减常数（天）
    pub blocked_decay_days: f64,
    /// 流动时间（取 max）
    pub flowed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// 阻挡时间（取 max）
    pub blocked_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl PipePatch {
    pub fn is_empty(&self) -> bool {
        self.raw_weight == 0.0 && self.blocked_delta == 0
    }
}

impl Ball {
    /// 距上次注水的天数
    fn idle_days(&self, now: chrono::DateTime<chrono::Utc>) -> f64 {
        (now - self.last_watered)
            .num_seconds()
            .max(0) as f64
            / 86_400.0
    }

    /// 稳定性 S 的有效值（`docs/01` 条目 12）
    ///
    /// `S_effective = S_stored × exp(-Δt / S_decay)`
    ///
    /// S 与 size_stored 正交：size 回答「被强化了多少」，S 回答「衰减得有多慢」。
    /// 但 S 本身也会退化——长期不活动的球，抗遗忘能力也会下降，
    /// 否则一个 20 次强化的老球会永远「永生」，衰减机制对它失效。
    ///
    /// `s_decay_days <= 0` 表示不衰减（测试用）。
    pub fn stability_effective(&self, now: chrono::DateTime<chrono::Utc>, s_decay_days: f64) -> f64 {
        if s_decay_days <= 0.0 {
            return self.ball_stability;
        }
        self.ball_stability * (-self.idle_days(now) / s_decay_days).exp()
    }

    /// 有效大小 = 存储大小 × 时间衰减（docs/03 §2.3）
    ///
    /// `exp(-Δt/S_effective)`：S 越大衰减越慢。只算不写回——物化在结算时做。
    ///
    /// 用 `S_effective` 而非 `S_stored`：S 自身也在退化（条目 12），
    /// 所以长期不活动的球衰减得比「固定 S」更快。
    pub fn size_effective(&self, now: chrono::DateTime<chrono::Utc>, s_decay_days: f64) -> f64 {
        let s = self
            .stability_effective(now, s_decay_days)
            .max(1e-6);
        self.ball_stored_size * (-self.idle_days(now) / s).exp()
    }

    /// 应用一个字段级补丁（结算落库时调用，**必须持锁且基于最新值**）
    ///
    /// 这是并发安全的关键：补丁里只有「加了多少水」，没有「结果是多少」。
    /// 基线、衰减、`room` 全部用 `self` 此刻的值现算，所以两个并发结算
    /// 顺序应用时不会互相覆盖。
    pub fn apply_patch(&mut self, patch: &BallPatch, now: chrono::DateTime<chrono::Utc>, p: &WaterParams) {
        let s_eff = self
            .stability_effective(now, p.s_decay_days)
            .max(1e-6);
        let base_eff = self.ball_stored_size * (-self.idle_days(now) / s_eff).exp();

        if patch.raw_size != 0.0 {
            let room = (1.0 - base_eff / self.ball_size_ceiling.max(1e-9)).max(0.0);
            self.ball_stored_size =
                (base_eff + patch.raw_size * room.powf(p.size_gamma)).clamp(0.0, self.ball_size_ceiling);
        }

        // S 只用原始水量增长：饱和后 size 停涨，但强化次数仍在累积（条目 15）
        if patch.raw_stability > 0.0 {
            self.ball_stability = grow_stability(s_eff, patch.raw_stability, p);
        }

        if patch.lit_delta > 0 {
            self.lit_count = self
                .lit_count
                .saturating_add(patch.lit_delta)
                .min(patch.lit_cap.max(1));
        }

        if let Some(status) = patch.status {
            self.status = status;
        }

        // 取 max 而不是 LWW：commit 顺序与 `now` 顺序可能不一致，
        // 倒退会让 `idle_days` 变大、`size_eff` 被多衰减一次。
        if let Some(t) = patch.watered_at {
            self.last_watered = self.last_watered.max(t);
        }

        self.revision = self.revision.saturating_add(1);
    }
}

impl Pipe {
    /// 有效粗细 = 存储粗细 × 时间衰减（docs/03 §3.4）
    pub fn effective_thickness(&self, now: chrono::DateTime<chrono::Utc>) -> f64 {
        let days = (now - self.last_flowed)
            .num_seconds()
            .max(0) as f64
            / 86_400.0;
        self.pipe_base_thickness * (-days / self.pipe_stability.max(1e-6)).exp()
    }

    /// 有效阻挡次数：长时间未被阻挡则逐渐遗忘（docs/03 §3.5）
    pub fn blocked_effective(&self, now: chrono::DateTime<chrono::Utc>, decay_days: f64) -> f64 {
        let Some(t) = self.last_blocked_at else {
            return f64::from(self.blocked_pass_count_stored);
        };
        let days = (now - t).num_seconds().max(0) as f64 / 86_400.0;
        f64::from(self.blocked_pass_count_stored) * (-days / decay_days.max(1e-6)).exp()
    }

    /// 应用一个字段级补丁（结算落库时调用，**必须持锁且基于最新值**）
    pub fn apply_patch(&mut self, patch: &PipePatch, now: chrono::DateTime<chrono::Utc>) {
        if patch.raw_weight != 0.0 {
            // 先物化衰减再加粗（`docs/01` 条目 3.6：w_eff 不落库，只有结算写回 w）
            let effective = self.effective_thickness(now);
            let ceiling = if patch.weight_ceiling > 0.0 { patch.weight_ceiling } else { f64::INFINITY };
            self.pipe_base_thickness = (effective + patch.raw_weight).min(ceiling);
        }
        if let Some(t) = patch.flowed_at {
            self.last_flowed = self.last_flowed.max(t);
        }

        if patch.blocked_delta > 0 {
            // 条目 3.15：写回的是「已衰减到当前时刻的值 + 新增量」
            let decayed = self.blocked_effective(now, patch.blocked_decay_days);
            let cap = patch.blocked_cap.max(1);
            self.blocked_pass_count_stored = ((decayed + f64::from(patch.blocked_delta)) as u32).min(cap);
            if let Some(t) = patch.blocked_at {
                self.last_blocked_at = Some(
                    self.last_blocked_at
                        .map_or(t, |e| e.max(t)),
                );
            }
        }

        self.revision = self.revision.saturating_add(1);
    }
}

fn default_ball_stability() -> f64 {
    7.0
}

/// S 的饱和增长（`docs/03` §4.6）
///
/// `S_new = S + (S_max - S) × delta / (delta + k)`
///
/// 用 `delta`（原始水量）而非 `size_delta`：饱和后 size 停涨，
/// 但强化次数仍在累积，否则到顶的球会「停止变牢固」（条目 15）。
pub fn grow_stability(s: f64, delta: f64, p: &WaterParams) -> f64 {
    if s >= p.s_max || delta <= 0.0 {
        return s;
    }
    let k = p.s_k.max(1e-9);
    (s + (p.s_max - s) * delta / (delta + k)).min(p.s_max)
}

fn default_pipe_stability() -> f64 {
    3.0
}

/// 内容条目
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Content {
    pub id: ContentId,
    /// 文本内容（**永远明文**）
    ///
    /// 压缩在存储层的 payload 序列化里做（条目 84），不在这里：
    /// `Content` 会被渲染、比较、合并、纠正，每条路径都要求拿到明文。
    /// 存进去的 `encoding` 只是持久化标记，读出来已解压。
    pub text: String,
    /// 编码方式
    pub encoding: ContentEncoding,
    /// 来源回合
    pub source: TurnId,
    /// 被注入次数
    pub injected_count: u32,
    /// 状态
    pub status: ContentStatus,
    /// 这条内容的产生时间（UTC，带时区）
    ///
    /// 用途：`as_of_date` 时间过滤——「截至某时间点记住了什么」（`docs/31` 评测协议）。
    /// 过滤只发生在**注入选择**那一步，不参与流动、结算、强度、衰减。
    ///
    /// 为什么不把时间拼进 `text`：那会污染嵌入——「2026-11-12T00:22:00+08:00
    /// 用户说他喜欢 Rust」的向量会被时间词稀释；而且没法用来过滤，要过滤得先
    /// 解析每条文本。
    ///
    /// `None` 表示旧数据（本字段引入前写入的）：过滤时回落到所属球的
    /// `created_at`，宁可多召回也不漏。
    #[serde(default)]
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// 管道（无向边）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pipe {
    pub id: PipeId,
    /// 端点 A（min(a,b) 语义）
    pub a: BallId,
    /// 端点 B（max(a,b) 语义）
    pub b: BallId,
    /// 管道粗细，A↔B 共享
    pub pipe_base_thickness: f64,
    /// 管道稳定度 S_pipe（天）：衰减时间常数（docs/03 §3.4）
    #[serde(default = "default_pipe_stability")]
    pub pipe_stability: f64,
    /// 最后一次被阻挡的时间（用于阻挡次数衰减，docs/03 §3.5）
    #[serde(default)]
    pub last_blocked_at: Option<chrono::DateTime<chrono::Utc>>,
    /// 被阻挡次数，A↔B 共享
    pub blocked_pass_count_stored: u32,
    /// 最后流动时间
    pub last_flowed: chrono::DateTime<chrono::Utc>,
    /// 创建来源
    pub source: PipeSource,
    /// 状态
    pub status: PipeStatus,
    /// 写版本号（与 `Ball::revision` 同构，同样无读取方，见那里的说明）
    #[serde(default)]
    pub revision: u64,
}

/// 流动中点亮球的快照
#[derive(Clone, Debug)]
pub struct LitBall {
    pub ball_id: BallId,
    /// 到达该球时的水量
    pub water: f64,
    /// 该球产生的补充量
    pub supplement: f64,
    /// 到达跳数
    pub depth: usize,
    /// 从哪条管道到达（起始球为 None）——用于“只强化真正被水走过的管道”
    pub via_pipe: Option<PipeId>,
}

/// 流动路径
#[derive(Clone, Debug)]
pub struct FlowPath {
    pub steps: Vec<LitBall>,
    pub pipes: Vec<PipeId>,
}

/// 注入块
#[derive(Clone, Debug)]
pub struct InjectionBlock {
    /// 原始内容（不含措辞），用于程序处理与去重
    pub text: String,
    /// 系统侧生成的完整渲染文本（含四档措辞），直接拼进注入区
    ///
    /// 条目 77：措辞不是装饰性文案，是**给模型的可靠性信号**——清晰档
    /// 表示内容明确可引用，模糊印象档表示方向大致对但细节可能不准。
    pub rendered: String,
    pub ball_ids: Vec<BallId>,
    /// 每个球从起始球走了几跳（与 `ball_ids` 一一对应，0 = 起始球本身）
    ///
    /// 诊断用：评测要回答「联想有没有用」，必须能区分「直接想起来的」
    /// 和「顺着水走过来的」。不暴露这个，所有召回指标都只能看到
    /// 「命中了谁」，看不到「怎么命中的」。
    pub hops: Vec<usize>,
    pub confidence: InjectionConfidence,
    pub token_count: usize,
}

/// 判别器输入
///
/// # 为什么 `candidate_archetypes` 和 `candidate_summaries` 是两个平行数组
///
/// 规则后端只需要「ID + 余弦」——余弦就是它的全部判据。
/// 决策模型后端（Jev-Style）要把候选**读成文本**再比较，需要摘要。
/// 拆成两个字段而不是合并成一个结构体，是为了让只读余弦的后端不必
/// 构造摘要、也不必为多出的字段做无谓的克隆（候选最多 20 条）。
#[derive(Clone, Debug, Default)]
pub struct JudgeInput {
    pub candidate_text: String,
    pub candidate_embedding: Vec<f32>,
    pub recent_window: Vec<String>,
    pub candidate_archetypes: Vec<(BallId, f32)>,
    /// 候选球的摘要文本（`(id, summary)`）
    ///
    /// 只给需要读文本的后端用（`BackendKind::DecisionModel`）。
    /// 规则后端忽略它；`Ort` 后端忽略它。
    /// 空表示「调用方没有提供摘要」——决策模型后端会退化为
    /// 只显示 ID 与余弦，并在 `Verdict.reason` 里标注降级原因。
    pub candidate_summaries: Vec<(BallId, String)>,
}

/// 判别器输出（裁决）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Verdict {
    pub should_judge: bool,
    pub offset_direction: String,
    pub emotion_valence: f64,
    pub emotion_intensity: f64,
    pub hit_dimensions: Vec<String>,
    pub belongs_to: Option<BallId>,
    pub belong_confidence: f64,
    pub reason: String,
}

/// 纠正审计记录
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CorrectionLog {
    pub id: uuid::Uuid,
    pub target_type: String,
    pub target_id: String,
    pub correction_type: CorrectionType,
    pub old_value: serde_json::Value,
    pub new_value: serde_json::Value,
    pub source: String,
    pub reason: String,
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub reversible: bool,
}

/// 一次注入的快照（`docs/01` 条目 91 隐式纠正的输入）
///
/// 隐式纠正要判断「注入过的记忆」与「用户后续输入」是否语义矛盾，
/// 所以必须知道上一轮注入了哪些球。宿主（dsh/pi）不该自己维护这份状态——
/// 它只调 `recall` 和 `archive_turn`，中间的「注入了什么」由内核记。
///
/// 只存球 ID 不存向量：球 embedding 会随强化 EMA 漂移，检测时读**当前**
/// 向量更符合「这条记忆现在是什么意思」。代价是几十字节/轮，可忽略。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct InjectionSnapshot {
    /// 产生这次注入的查询标识
    pub qid: String,
    /// 注入了哪些球
    pub ball_ids: Vec<BallId>,
    /// 时间
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

/// 子图（流动加载）
#[derive(Clone, Debug)]
pub struct SubGraph {
    pub balls: Vec<Ball>,
    pub pipes: Vec<Pipe>,
    /// 加载这份子图时的图版本号（docs/01 条目 78）
    ///
    /// `0` = 未知（测试构造的子图），结算遇到 0 时跳过版本校验。
    /// 生产路径由 `StorageBackend::load_subgraph` 填入真实值。
    pub graph_version: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use proptest::prelude::*;

    fn make_ball(size: f64, last_watered: chrono::DateTime<Utc>) -> Ball {
        Ball {
            id: BallId(1),
            embedding: vec![1.0, 0.0],
            ball_stored_size: size,
            ball_size_ceiling: 10.0,
            content_list: vec![],
            content_list_max: 5,
            last_watered,
            ball_stability: 7.0,
            lit_count: 0,
            status: BallStatus::Active,
            domain: None,
            created_at: last_watered,
            schema_version: 1,
            revision: 0,
        }
    }

    fn make_pipe(thickness: f64, last_flowed: chrono::DateTime<Utc>) -> Pipe {
        Pipe {
            id: PipeId(1),
            a: BallId(1),
            b: BallId(2),
            pipe_base_thickness: thickness,
            pipe_stability: 3.0,
            last_blocked_at: None,
            blocked_pass_count_stored: 0,
            last_flowed,
            source: PipeSource::NewBall,
            status: PipeStatus::Active,
            revision: 0,
        }
    }

    /// 条目 12：S 自身也随时间衰减，否则强化的老球会「永生」
    #[test]
    fn stability_effective_decays_with_idle_time() {
        let now = Utc::now();
        let mut b = make_ball(10.0, now - Duration::days(365));
        b.ball_stability = 365.0;
        let s = b.stability_effective(now, 365.0);
        assert!((s - 365.0 * (-1.0f64).exp()).abs() < 1e-6, "365 天 idle、S_decay=365 应衰减到 1/e，实际 {s}");
        assert!((b.stability_effective(now, 0.0) - 365.0).abs() < 1e-9, "S_decay=0 表示不衰减（测试用）");
    }

    /// 条目 12：size 衰减用 `S_effective`，所以 S 退化会让 size 衰减更快
    #[test]
    fn size_effective_uses_decayed_stability() {
        let now = Utc::now();
        let mut b = make_ball(10.0, now - Duration::days(365));
        b.ball_stability = 365.0;
        let with_decay = b.size_effective(now, 365.0);
        let without = b.size_effective(now, 0.0);
        assert!(with_decay < without, "S 衰减后 size 应更小：{with_decay} < {without}");
    }

    /// 衰减是连续曲线，不是「到期归档」的开关
    ///
    /// 只测「归档 / 不归档」两个端点时，中间曲线长什么样是不知道的——
    /// 而扩散范围、注入排序都依赖 `size_effective` 的连续取值。
    #[test]
    fn size_effective_decays_monotonically() {
        let now = Utc::now();
        let at = |days: i64| {
            let mut b = make_ball(10.0, now);
            b.ball_stability = 30.0;
            b.last_watered = now - Duration::days(days);
            b.size_effective(now, 0.0)
        };
        let vals: Vec<f64> = [0, 7, 30, 90, 365]
            .iter()
            .map(|d| at(*d))
            .collect();
        for w in vals.windows(2) {
            assert!(w[0] > w[1], "衰减必须严格单调递减：{vals:?}");
        }
        assert!((vals[0] - 10.0).abs() < 1e-9, "刚注水不该衰减：{}", vals[0]);
        assert!(vals[4] < 0.01, "一年后应几乎归零：{}", vals[4]);
    }

    /// `ball_stability_decay_days` 是**时间常数**（e-folding），不是半衰期
    ///
    /// 公式是 `exp(-Δt/S)`：idle = S 时衰减到 `1/e ≈ 0.368`，不是 0.5。
    /// 这条断言把语义钉死——参数名里没有「half」，文档也没有，
    /// 但把时间常数误当半衰期是极常见的误读，用测试锁住。
    #[test]
    fn size_effective_time_constant_is_one_over_e() {
        let now = Utc::now();
        let mut b = make_ball(10.0, now);
        b.ball_stability = 30.0;
        b.last_watered = now - Duration::days(30);
        let eff = b.size_effective(now, 0.0);
        assert!((eff - 10.0 / std::f64::consts::E).abs() < 1e-6, "idle = S 应衰减到 1/e：实际 {eff}");
        assert!((eff - 5.0).abs() > 1.0, "不该是半衰期语义：{eff}");
    }

    #[test]
    fn fresh_ball_has_no_decay() {
        let now = Utc::now();
        let b = make_ball(5.0, now);
        assert!((b.size_effective(now, 0.0) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn ball_size_decays_with_one_stability_constant() {
        let now = Utc::now();
        let b = make_ball(10.0, now - Duration::days(7));
        // Δt = S = 7 天 → 衰减到 1/e
        assert!((b.size_effective(now, 0.0) - 10.0 * (-1.0f64).exp()).abs() < 1e-6);
    }

    #[test]
    fn pipe_thickness_decays_with_its_own_constant() {
        let now = Utc::now();
        let p = make_pipe(1.0, now - Duration::days(3));
        assert!((p.effective_thickness(now) - (-1.0f64).exp()).abs() < 1e-6);
    }

    #[test]
    fn blocked_count_decays_after_idle_period() {
        let now = Utc::now();
        let mut p = make_pipe(0.5, now);
        p.blocked_pass_count_stored = 4;
        assert_eq!(p.blocked_effective(now, 7.0), 4.0, "无阻挡时间戳时按存储值");

        p.last_blocked_at = Some(now - Duration::days(7));
        assert!((p.blocked_effective(now, 7.0) - 4.0 * (-1.0f64).exp()).abs() < 1e-6);
    }

    #[test]
    fn old_schema_payload_deserializes_with_defaults() {
        // 旧数据没有 ball_stability / pipe_stability / last_blocked_at
        let json = r#"{
            "id": 1, "embedding": [1.0], "ball_stored_size": 2.0,
            "ball_size_ceiling": 10.0, "content_list": [], "content_list_max": 5,
            "last_watered": "2026-01-01T00:00:00Z", "lit_count": 0,
            "status": "Active", "domain": null,
            "created_at": "2026-01-01T00:00:00Z", "schema_version": 1
        }"#;
        let b: Ball = serde_json::from_str(json).expect("旧数据必须可读");
        assert_eq!(b.ball_stability, 7.0);
    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(300))]

        /// 不变量：阻塞计数衰减后非负、不超过存储值（衰减只减不增）
        #[test]
        fn blocked_effective_is_non_negative_and_bounded(
            stored in 0u32..1000,
            days_ago in 0.0f64..3650.0,
            s in 0.1f64..30.0,
        ) {
            let now = Utc::now();
            let mut p = make_pipe(0.5, now);
            p.blocked_pass_count_stored = stored;
            p.last_blocked_at = Some(now - Duration::seconds((days_ago * 86400.0) as i64));
            let eff = p.blocked_effective(now, s);
            prop_assert!(eff >= 0.0, "阻塞计数为负：{}", eff);
            prop_assert!(eff <= stored as f64 + 1e-9, "衰减后反而变大：{} > {}", eff, stored);
        }

        /// 不变量：size_effective ∈ [0, size]（衰减只减不增，永不为负）
        #[test]
        fn size_effective_is_bounded(
            size in 0.0f64..10.0,
            days_ago in 0.0f64..3650.0,
            s in 0.1f64..30.0,
        ) {
            let now = Utc::now();
            let mut b = make_ball(size, now);
            b.ball_stability = s;
            b.last_watered = now - Duration::seconds((days_ago * 86400.0) as i64);
            let eff = b.size_effective(now, 0.0);
            prop_assert!(eff >= 0.0, "有效大小为负：{}", eff);
            prop_assert!(eff <= size + 1e-9, "衰减后反而变大：{} > {}", eff, size);
        }
    }
}
