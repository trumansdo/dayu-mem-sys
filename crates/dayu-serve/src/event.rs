//! 图事件：SSE 推送的消息体
//!
//! 事件只带「发生了什么」的最小信息，不带完整图快照——
//! 前端收到事件后自己决定是重拉快照还是只更新局部。
//! 每次事件都推全量图会让 5000 球的会话每秒传几十 MB。

use serde::Serialize;

/// 一次流动的摘要
#[derive(Debug, Clone, Serialize)]
pub struct FlowSummary {
    pub request_id: String,
    pub query: String,
    pub start_count: usize,
    pub lit_count: usize,
    pub max_depth: usize,
    pub injected_count: usize,
    pub elapsed_ms: u64,
}

/// 图事件
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GraphEvent {
    /// 一次召回完成
    Flow(FlowSummary),
    /// 图结构变了（存档、纠正、巩固），前端应重拉快照
    GraphChanged { graph_version: u64, reason: &'static str },
}

impl GraphEvent {
    /// SSE 事件名（前端 `addEventListener` 用它分流）
    pub fn name(&self) -> &'static str {
        match self {
            Self::Flow(_) => "flow",
            Self::GraphChanged { .. } => "graph_changed",
        }
    }
}
