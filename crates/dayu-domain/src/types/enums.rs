//! 枚举：状态与类型
//!
//! 封闭世界，新增变体编译器强制处理。

use super::ids::BallId;
use serde::{Deserialize, Serialize};

/// 球的状态
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum BallStatus {
    /// 活跃，参与流动和结算
    Active,
    /// 被隐式纠正标记，待离线巩固确认
    Contested,
    /// 已归档，不参与常规流动，强线索可临时唤醒
    Archived,
    /// 已删除：系统里唯一不可逆的状态（`docs/01` 条目 100）
    ///
    /// 只由用户显式「永远忘掉」并二次确认触发，执行物理删除或加密归档。
    /// 注意不是软删除——软删是 `Archived`（可被强线索唤醒）。
    Deleted,
}

impl BallStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            BallStatus::Active => "active",
            BallStatus::Contested => "contested",
            BallStatus::Archived => "archived",
            BallStatus::Deleted => "deleted",
        }
    }
}

/// 管道状态
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum PipeStatus {
    Active,
    Archived,
}

impl PipeStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            PipeStatus::Active => "active",
            PipeStatus::Archived => "archived",
        }
    }
}

/// 内容编码方式
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ContentEncoding {
    /// 原始文本
    Raw,
    /// rmw-utf8 压缩
    RmwUtf8,
}

/// 内容状态
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ContentStatus {
    Active,
    /// 被纠正软删（条目 88）：留在存储里、不参与渲染，可通过日志回滚恢复
    ///
    /// 与 `Evicted` 不同：`Evicted` 是冷热分层淘汰（条目 85），
    /// 内容还在但被移到冷层；`Archived` 是「用户说这条不对」，语义是纠正。
    Archived,
    /// 冷层淘汰（条目 85）
    Evicted,
}

/// 管道创建来源
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum PipeSource {
    /// 新球接图
    NewBall,
    /// 共激活建边
    CoActivation,
    /// 离线相似补边
    OfflineSimilarity,
    /// 手动建边
    Manual,
    /// 球分裂时管道重定向（条目 649）
    ///
    /// 单独一个变体而不是复用 `Manual`：分裂产生的边要能被区分出来，
    /// 否则观测时看不出「这张图里有多少关联是从旧球复制来的」。
    Split,
}

/// 纠正类型
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum CorrectionType {
    DeleteContent,
    UpdateContent,
    DeleteBall,
    UpdateBall,
    MergeBall,
    SplitBall,
    DeletePipe,
    ForgetBall,
    RejectRecall,
}

/// 注入置信度
///
/// 四档的**分界值全部可配**（`docs/02` 条目 5.15）：
/// `render_clear_threshold`（默认 0.7）、`render_deep_impression_threshold`（0.6）、
/// `render_impression_threshold`（0.5）、`impression_threshold`（0.3）。
/// 低于 `impression_threshold` 的球不注入——「想不起具体内容」对回答没有价值。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum InjectionConfidence {
    /// 清晰档：内容明确、可放心引用
    Clear,
    /// 印象档·深：大致方向对
    DeepImpression,
    /// 印象档·中
    Impression,
    /// 印象档·浅
    FaintImpression,
}

impl InjectionConfidence {
    pub fn as_str(&self) -> &'static str {
        match self {
            InjectionConfidence::Clear => "clear",
            InjectionConfidence::DeepImpression => "deep_impression",
            InjectionConfidence::Impression => "impression",
            InjectionConfidence::FaintImpression => "faint_impression",
        }
    }
}

/// 注入预算模式
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum InjectionMode {
    /// 按 token 预算
    Token,
    /// 按球数上限
    BallCount,
}

/// 多出边水量分配模式
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum SplitMode {
    /// 按 `1 + w` 加权：粗管多分、细管少分但保底非零（生产默认）
    #[default]
    Weighted,
    /// 平均分配：仅用于对照实验，不作为生产配置
    Equal,
}

/// 冲突处理策略
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ConflictStrategy {
    /// 重算增量
    Recompute,
    /// 中止
    Abort,
}

/// 判别器后端类型（条目 99：按配置分派）
///
/// # 序列化形式
///
/// 用 `snake_case`（`"rule"` / `"ort"` / `"decision_model"`），与
/// `embedding_backend = "http"` 的写法保持一致。同时保留 PascalCase
/// 别名，因为早期配置与测试写的是 `"Rule"`——两种都能读。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// ONNX 模型后端（嵌入 + 规则，或未来的决策小模型）
    #[serde(alias = "Ort")]
    Ort,
    /// 纯规则后端：不加载任何模型，只用嵌入相似度与阈值
    ///
    /// 与 `Ort` 的区别不是「有没有嵌入」——嵌入来自 `EmbeddingBackend`，
    /// 两个后端共用；区别是 `Ort` 还会加载判别模型本身。
    #[serde(alias = "Rule")]
    Rule,
    /// Jev-Style 决策小模型（GGUF + `llama-cpp-2`）
    ///
    /// 与 `Ort` / `Rule` 的本质区别：它**读文本**。
    /// 把「候选文本」与「各候选球的摘要」渲染成多选判定格式，
    /// 用 slot logits 打分，softmax 后取 argmax 作为归属。
    /// 配置见 `DecisionModelConfig`。
    #[serde(alias = "DecisionModel")]
    DecisionModel,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ort => "ort",
            Self::Rule => "rule",
            Self::DecisionModel => "decision_model",
        }
    }
}

/// 判别器能力声明（条目 97）
///
/// 显式声明后端能产出哪些可选字段。调用方据此决定「这个字段能不能用」，
/// 而不是拿到一个恒为默认值的字段去猜。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeCapabilities {
    /// 能否产出情绪效价 / 强度
    pub emotion: bool,
    /// 能否产出偏移方向
    pub offset_direction: bool,
    /// 能否产出命中的人格维度
    pub hit_dimensions: bool,
    /// 能否产出自然语言理由
    pub reason: bool,
}

/// 球创建状态
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BallCreationStatus {
    /// 灰区：显著性不足，暂挂 tentative
    Tentative,
    /// 确认创建
    Confirmed,
}

/// 判别器处理结果
#[derive(Clone, Debug)]
pub enum JudgeResult {
    /// 丢弃：不起念
    Discard { reason: String },
    /// 归属已有球
    Attach {
        ball_id: BallId,
        confidence: f64,
    },
    /// 创建新球
    Create {
        status: BallCreationStatus,
        reason: String,
        embedding: Vec<f32>,
        text: String,
    },
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ball_status_as_str() {
        assert_eq!(BallStatus::Active.as_str(), "active");
        assert_eq!(BallStatus::Archived.as_str(), "archived");
    }
}
