//! 后端接口的 DTO 与请求封装
//!
//! 字段名与 `/graph/*` 的 JSON 一一对应。放在独立模块而不是 `app.rs`：
//! 接口改了只需要改这里，UI 代码不受影响。

use serde::Deserialize;

/// 球节点
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BallNode {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub size: f64,
    pub size_effective: f64,
    pub lit_count: u64,
    pub status: String,
}

/// 管道边
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct PipeEdge {
    pub a: String,
    pub b: String,
    pub w: f64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Aggregates {
    pub ball_total: usize,
    pub ball_active: usize,
    pub ball_archived: usize,
    pub pipe_count: usize,
}

/// 图快照
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Snapshot {
    pub profile: String,
    pub layout_version: u64,
    pub layout_ms: u64,
    pub truncated: bool,
    pub balls: Vec<BallNode>,
    pub pipes: Vec<PipeEdge>,
    pub aggregates: Aggregates,
}

/// 一条点亮记录
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct LitRecord {
    pub ball_id: String,
    pub water: f64,
    pub supplement: f64,
    pub depth: usize,
    pub via_pipe: Option<u64>,
}

/// 一次召回的轨迹
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ActivationTrace {
    pub request_id: String,
    pub query: String,
    pub start_balls: Vec<String>,
    pub lit_balls: Vec<LitRecord>,
    pub injected: Vec<String>,
    pub depth_histogram: std::collections::BTreeMap<String, usize>,
    pub max_depth: usize,
    pub elapsed_ms: u64,
}

/// 健康检查
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Health {
    pub status: String,
    pub version: String,
    pub uptime_secs: u64,
    pub dim: usize,
}

/// 请求失败
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError(pub String);

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// 前端使用的 base URL
///
/// 同源部署时为空串（走相对路径）；`trunk serve` 开发时指向 7788。
fn base_url() -> String {
    // 开发模式下页面在 :8080、后端在 :7788，需要跨端口。
    // 生产模式（rust-embed 或 ServeDir）同源，用相对路径。
    let loc = web_sys::window()
        .and_then(|w| w.location().port().ok())
        .unwrap_or_default();
    if loc == "8080" {
        "http://127.0.0.1:7788".to_string()
    } else {
        String::new()
    }
}

async fn get_json<T: for<'de> Deserialize<'de>>(path: &str) -> Result<T, ApiError> {
    let url = format!("{}{}", base_url(), path);
    let resp = gloo_net::http::Request::get(&url)
        .send()
        .await
        .map_err(|e| ApiError(format!("请求 {url} 失败：{e}")))?;
    if !resp.ok() {
        return Err(ApiError(format!(
            "{url} 返回 {}：{}",
            resp.status(),
            resp.status_text()
        )));
    }
    resp.json::<T>()
        .await
        .map_err(|e| ApiError(format!("解析 {url} 响应失败：{e}")))
}

/// 拉健康检查
pub async fn health() -> Result<Health, ApiError> {
    get_json("/admin/health").await
}

/// 拉图快照
pub async fn snapshot(profile: &str, limit: usize) -> Result<Snapshot, ApiError> {
    get_json(&format!("/graph/snapshot?profile={profile}&limit={limit}")).await
}

/// 拉最近的流动轨迹
pub async fn recent_activations(n: usize) -> Result<Vec<ActivationTrace>, ApiError> {
    get_json(&format!("/graph/activation?n={n}")).await
}
