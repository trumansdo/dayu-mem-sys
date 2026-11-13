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

/// 一次召回的诊断
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct RecallDiag {
    pub score: f64,
    pub semantic_sim: f64,
    pub hop: usize,
    pub is_start: bool,
    pub tier: String,
}

/// 球自身的状态
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BallDiag {
    pub size: f64,
    pub size_effective: f64,
    pub lit_count: u64,
}

/// 一条被注入的记忆
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct MemoryOut {
    pub memory_id: String,
    pub content: String,
    pub session_id: Option<String>,
    pub turn_idx: Option<i64>,
    pub session_idx: Option<i64>,
    pub status: String,
    pub recall: RecallDiag,
    pub ball: BallDiag,
}

/// `/mem/recall` 的响应
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct RecallResp {
    pub request_id: String,
    pub memories: Vec<MemoryOut>,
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

async fn post_json<B: serde::Serialize, T: for<'de> Deserialize<'de>>(
    path: &str,
    body: &B,
) -> Result<T, ApiError> {
    let url = format!("{}{}", base_url(), path);
    let resp = gloo_net::http::Request::post(&url)
        .json(body)
        .map_err(|e| ApiError(format!("序列化请求失败：{e}")))?
        .send()
        .await
        .map_err(|e| ApiError(format!("请求 {url} 失败：{e}")))?;
    if !resp.ok() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(ApiError(format!("{url} 返回 {status}：{text}")));
    }
    resp.json::<T>()
        .await
        .map_err(|e| ApiError(format!("解析 {url} 响应失败：{e}")))
}

/// 拉健康检查
pub async fn health() -> Result<Health, ApiError> {
    get_json("/admin/health").await
}

/// 召回：问一句，拿回被注入的记忆
///
/// 不用 GET 是因为 query 可能很长，且未来会带 `as_of_date` 等参数。
pub async fn recall(query: &str, top_k: usize) -> Result<RecallResp, ApiError> {
    post_json(
        "/mem/recall",
        &serde_json::json!({ "query": query, "top_k": top_k }),
    )
    .await
}

/// 拉图快照
pub async fn snapshot(profile: &str, limit: usize) -> Result<Snapshot, ApiError> {
    get_json(&format!("/graph/snapshot?profile={profile}&limit={limit}")).await
}

/// 拉最近的流动轨迹
pub async fn recent_activations(n: usize) -> Result<Vec<ActivationTrace>, ApiError> {
    get_json(&format!("/graph/activation?n={n}")).await
}

/// 一条关联管道（球详情里用）
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct PipeRef {
    pub peer: String,
    pub peer_preview: String,
    pub w: f64,
}

/// 单球详情
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BallDetail {
    pub id: String,
    pub content: String,
    pub contents: Vec<String>,
    pub size: f64,
    pub size_ceiling: f64,
    pub size_effective: f64,
    pub stability_days: f64,
    pub lit_count: u64,
    pub status: String,
    pub domain: Option<String>,
    pub created_at: String,
    pub last_watered: String,
    pub pipes: Vec<PipeRef>,
}

/// 拉单球详情（点击拾取用）
pub async fn ball_detail(id: &str) -> Result<BallDetail, ApiError> {
    get_json(&format!("/graph/ball/{id}")).await
}

/// 一次流动的摘要（SSE 推送）
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct FlowSummary {
    pub request_id: String,
    pub query: String,
    pub start_count: usize,
    pub lit_count: usize,
    pub max_depth: usize,
    pub injected_count: usize,
    pub elapsed_ms: u64,
}

/// 图变化事件（SSE 推送）
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct GraphChanged {
    pub graph_version: u64,
    pub reason: String,
}

/// 订阅 SSE 事件流
///
/// 返回 `EventSource`，调用方负责在不需要时 `close()`。
/// 用 `EventSource` 而不是 fetch + ReadableStream：浏览器原生重连，
/// 服务重启后前端会自动恢复，不用自己写退避重试。
pub fn subscribe_events(
    on_flow: impl Fn(FlowSummary) + 'static,
    on_graph_changed: impl Fn(GraphChanged) + 'static,
) -> Result<web_sys::EventSource, ApiError> {
    use wasm_bindgen::JsCast;

    let url = format!("{}/graph/stream", base_url());
    let es = web_sys::EventSource::new(&url)
        .map_err(|e| ApiError(format!("EventSource 创建失败：{e:?}")))?;

    // 命名事件需要 addEventListener，onmessage 只收无名事件
    let flow_cb = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
        move |ev: web_sys::MessageEvent| {
            let Some(text) = ev.data().as_string() else {
                return;
            };
            match serde_json::from_str::<FlowSummary>(&text) {
                Ok(s) => on_flow(s),
                Err(e) => leptos::logging::warn!("flow 事件解析失败：{e}"),
            }
        },
    );
    es.add_event_listener_with_callback("flow", flow_cb.as_ref().unchecked_ref())
        .ok();
    flow_cb.forget(); // 与 EventSource 同生命周期，不主动释放

    let changed_cb = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
        move |ev: web_sys::MessageEvent| {
            let Some(text) = ev.data().as_string() else {
                return;
            };
            match serde_json::from_str::<GraphChanged>(&text) {
                Ok(c) => on_graph_changed(c),
                Err(e) => leptos::logging::warn!("graph_changed 解析失败：{e}"),
            }
        },
    );
    es.add_event_listener_with_callback("graph_changed", changed_cb.as_ref().unchecked_ref())
        .ok();
    changed_cb.forget();

    Ok(es)
}
