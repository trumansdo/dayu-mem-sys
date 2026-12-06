//! 集成测试：锁定 HTTP 契约
//!
//! 存在的理由：`dayu-mem-serve` 的接口是外部 Agent 与评测 harness 的唯一契约面。
//! 重构（拆模块、改路由、换响应体）时，这些测试保证「行为不变」这一条红线。
//!
//! 用 `tower::ServiceExt::oneshot` 直接调 `Router`，不绑端口、不起进程。

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use dayu_domain::types::Config;
use dayu_embedding::test::TestEmbeddingBackend;
use dayu_mem_serve::{api, state::Registry};
use serde_json::{Value, json};
use tower::ServiceExt;

const DIM: usize = 64;

/// 构造一个只跑在内存里的服务实例。
///
/// `TestEmbeddingBackend` 是确定性的：相同文本永远得到相同向量，
/// 所以断言可以写死具体数值而不必担心哈希漂移。
fn make_router() -> axum::Router {
    let config = Arc::new(Config::default());
    let backend = Arc::new(TestEmbeddingBackend::new(DIM));
    let dir = tempfile::tempdir().expect("tempdir");
    // tempdir 在函数返回时被删；Registry 只需要目录存在即可建库，
    // 测试进程内文件句柄由 Registry 持有，删目录不影响已打开的库。
    let reg = Registry::new(config, backend, dir.path().to_path_buf(), Some(0.8)).expect("registry 构造失败");
    api::router(Arc::new(reg), None)
}

async fn call(router: axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    let req = match body {
        Some(v) => req
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => req.body(Body::empty()).unwrap(),
    };
    let resp = router
        .oneshot(req)
        .await
        .expect("请求失败");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .expect("读取响应体失败");
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, value)
}

// ============================================================
// /admin/health
// ============================================================

#[tokio::test]
async fn admin_health_returns_json() {
    // JSON 而非纯文本：监控需要区分「进程活着」与「嵌入后端就绪」。
    let router = make_router();
    let (status, body) = call(router, "GET", "/admin/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], json!("ok"));
    assert_eq!(body["dim"], json!(DIM), "dim 应等于后端实际维度");
    assert!(
        body["version"]
            .as_str()
            .is_some(),
        "version 缺失"
    );
    assert!(
        body["uptime_secs"]
            .as_u64()
            .is_some(),
        "uptime_secs 缺失"
    );
}

// ============================================================
// /admin/reset
// ============================================================

#[tokio::test]
async fn admin_reset_returns_ok() {
    let router = make_router();
    let (status, body) = call(router, "POST", "/admin/reset", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], json!(true));
}

// ============================================================
// /admin/stats
// ============================================================

#[tokio::test]
async fn admin_stats_reports_counts() {
    let router = make_router();
    let turns: Vec<Value> = (0..3)
        .map(|i| turn("s1", i, &format!("第 {i} 条：缓存穿透用布隆过滤器挡住不存在的 key")))
        .collect();
    call(router.clone(), "POST", "/mem/archive_batch", Some(json!({ "turns": turns }))).await;

    let (status, body) = call(router, "GET", "/admin/stats", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ball_total"], json!(3));
    assert_eq!(body["ball_active"], json!(3));
    assert_eq!(body["ball_archived"], json!(0));
    // 同 session 三回合 → 两条管道
    assert_eq!(body["pipe_count"], json!(2));
    assert!(
        body["graph_version"]
            .as_u64()
            .unwrap()
            > 0,
        "图版本应递增"
    );
}

// ============================================================
// /admin/sweep
// ============================================================

#[tokio::test]
async fn admin_sweep_runs_and_reports() {
    let router = make_router();
    let (status, body) = call(router, "POST", "/admin/sweep", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "sweep 失败：{body}");
    for k in ["merged", "split", "pipes_added", "archived", "errors"] {
        assert!(body[k].as_u64().is_some(), "{k} 缺失");
    }
}

// ============================================================
// /store + /search 往返
// ============================================================

fn turn(session: &str, idx: i64, content: &str) -> Value {
    json!({
        "content": content,
        "role": "user",
        "session_id": session,
        "turn_idx": idx,
        "session_idx": 0,
    })
}

#[tokio::test]
async fn store_returns_memory_id() {
    let router = make_router();
    let (status, body) =
        call(router, "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, "用户喜欢 Rust") }))).await;
    assert_eq!(status, StatusCode::OK);
    let id = body["memory_id"]
        .as_str()
        .expect("memory_id 缺失");
    assert!(!id.is_empty(), "memory_id 不能为空");
    assert!(id.starts_with("ball_") && id[5..].parse::<u64>().is_ok(), "memory_id 应为 ball_<u64>：{id}");
    assert_eq!(body["action"], json!("created"));
}

/// 短文本走单球路径：`memory_ids` 只有一个元素，且等于 `memory_id`。
#[tokio::test]
async fn short_turn_is_single_ball() {
    let router = make_router();
    let (status, body) =
        call(router, "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, "用户喜欢 Rust") }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["action"], json!("created"));
    let ids = body["memory_ids"]
        .as_array()
        .expect("memory_ids 缺失");
    assert_eq!(ids.len(), 1, "短文本不应切分");
    assert_eq!(ids[0], body["memory_id"], "memory_id 应是 memory_ids[0]");
}

/// 长文本切分：多个球，`action` 为 `chunked`，`memory_id` 仍是首球。
#[tokio::test]
async fn long_turn_is_chunked_into_multiple_balls() {
    // 40 个互不相同的句子，总长 > 1200 字，必然跨过 中档 档。
    let text: String = (0..40)
        .map(|i| format!("第{i}个话题讲的是完全不同的内容，涉及编号{i}的独立要点和{i}号约束。"))
        .collect::<Vec<_>>()
        .join("");
    assert!(text.chars().count() > 1200, "测试文本应足够长：{}", text.chars().count());

    let router = make_router();
    let (status, body) =
        call(router.clone(), "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, &text) }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["action"], json!("chunked"), "长文本应切分");

    let ids = body["memory_ids"]
        .as_array()
        .expect("memory_ids 缺失");
    assert!(ids.len() > 1, "切分后应有多个球，实际 {}", ids.len());
    assert_eq!(ids[0], body["memory_id"], "memory_id 应是首球");

    // 同轮多段应连成链：球数 N 需要 N-1 条管道。
    let (_, stats) = call(router, "GET", "/admin/stats", None).await;
    let balls = stats["ball_total"]
        .as_u64()
        .unwrap();
    let pipes = stats["pipe_count"]
        .as_u64()
        .unwrap();
    assert_eq!(balls, ids.len() as u64, "球数应等于段数");
    assert_eq!(pipes, balls - 1, "同轮相邻段应连成一条链");
}

#[tokio::test]
async fn store_batch_returns_memory_ids() {
    let router = make_router();
    let (status, body) = call(
        router,
        "POST",
        "/mem/archive_batch",
        Some(json!({
            "turns": [
                turn("s1", 0, "用户喜欢 Rust"),
                turn("s1", 1, "用户偏好简洁输出"),
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ids = body["memory_ids"]
        .as_array()
        .expect("memory_ids 缺失");
    assert_eq!(ids.len(), 2, "两条 turn 应产生两个 id");
}

#[tokio::test]
async fn search_returns_memories_with_diagnostics() {
    let router = make_router();
    // 先存一条，再查同一段文本——TestEmbeddingBackend 对相同文本给出相同向量，
    // 余弦必为 1，这条球一定是起始球。
    let (_, stored) =
        call(router.clone(), "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, "用户喜欢 Rust") }))).await;
    let stored_id = stored["memory_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) =
        call(router, "POST", "/mem/recall", Some(json!({ "query": "用户喜欢 Rust", "top_k": 5 }))).await;
    assert_eq!(status, StatusCode::OK);
    let memories = body["memories"]
        .as_array()
        .expect("memories 缺失");
    assert!(!memories.is_empty(), "应至少命中一条");

    let hit = memories
        .iter()
        .find(|m| m["memory_id"].as_str() == Some(stored_id.as_str()))
        .expect("刚存的球必须在结果里");

    // 诊断字段是评测侧唯一能观测「联想有没有生效」的窗口，逐个锁定。
    assert_eq!(hit["recall"]["tier"].as_str(), Some("clear"), "余弦 1.0 应为 clear 档");
    assert_eq!(hit["recall"]["is_start"], json!(true), "余弦 1.0 必为起始球");
    assert_eq!(hit["recall"]["hop"], json!(0), "起始球跳数为 0");
    assert!(
        hit["recall"]["semantic_sim"]
            .as_f64()
            .unwrap()
            > 0.99,
        "相同文本的余弦应接近 1"
    );
    assert_eq!(hit["status"].as_str(), Some("active"));
    assert!(
        hit["ball"]["size_effective"]
            .as_f64()
            .unwrap()
            > 0.0,
        "size_effective 应为正"
    );
    assert_eq!(hit["session_id"].as_str(), Some("s1"));
    assert_eq!(hit["turn_idx"], json!(0));
}

#[tokio::test]
async fn search_honours_top_k() {
    let router = make_router();
    let turns: Vec<Value> = (0..8)
        .map(|i| turn("s1", i, &format!("第 {i} 条对话内容：用户询问了缓存穿透的解决办法")))
        .collect();
    call(router.clone(), "POST", "/mem/archive_batch", Some(json!({ "turns": turns }))).await;

    let (status, body) = call(router, "POST", "/mem/recall", Some(json!({ "query": "对话", "top_k": 3 }))).await;
    assert_eq!(status, StatusCode::OK, "search 失败：{body}");
    let memories = body["memories"]
        .as_array()
        .expect("memories 缺失");
    assert!(memories.len() <= 3, "top_k=3 时最多返回 3 条");
}

#[tokio::test]
async fn search_on_empty_store_returns_empty_list_not_error() {
    // 「没有起始球」是正常状态：空库检索应得 200 + 空数组，
    // 而不是 500。harness 靠这个区分「没找到」与「服务挂了」。
    let router = make_router();
    let (status, body) = call(router, "POST", "/mem/recall", Some(json!({ "query": "任何东西", "top_k": 5 }))).await;
    assert_eq!(status, StatusCode::OK, "空库检索不应报错：{body}");
    assert_eq!(
        body["memories"]
            .as_array()
            .map(|a| a.len()),
        Some(0),
        "空库应返回空列表"
    );
}

// ============================================================
// /mem/inject
// ============================================================

/// `/mem/inject` 返回 `text/plain`，不能用 `call`（它假定 JSON）。
async fn call_text(
    router: axum::Router,
    uri: &str,
    body: Value,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = router
        .oneshot(req)
        .await
        .expect("请求失败");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .expect("读取响应体失败");
    (status, headers, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn inject_returns_plain_text_not_json() {
    let router = make_router();
    call(
        router.clone(),
        "POST",
        "/mem/archive",
        Some(json!({ "turn": turn("s1", 0, "用户喜欢 Rust") })),
    )
    .await;

    let (status, headers, text) =
        call_text(router, "/mem/inject", json!({ "query": "用户喜欢 Rust", "top_k": 5 })).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert!(!text.is_empty(), "应返回注入文本");
    // 内核拼的是四档措辞，不是裸内容：这个断言锁定「措辞没被丢掉」。
    assert!(
        text.contains("记得") || text.contains("印象"),
        "注入文本应带四档措辞，实际：{text}"
    );
    assert!(text.contains("用户喜欢 Rust"), "注入文本应含内容，实际：{text}");
}

#[tokio::test]
async fn inject_on_empty_store_returns_empty_body_not_error() {
    let router = make_router();
    let (status, headers, text) =
        call_text(router, "/mem/inject", json!({ "query": "任何东西", "top_k": 5 })).await;

    assert_eq!(status, StatusCode::OK, "空库不应报错");
    assert_eq!(text, "", "空库应返回空串，不是 404/500");
    // 空结果也要有 request_id：否则「注入过但什么都没给」无法反查。
    assert!(
        headers
            .get("x-request-id")
            .is_some(),
        "空结果也应返回 X-Request-Id"
    );
}

#[tokio::test]
async fn inject_request_id_is_queryable_by_activation() {
    let router = make_router();
    call(
        router.clone(),
        "POST",
        "/mem/archive",
        Some(json!({ "turn": turn("s1", 0, "用户喜欢 Rust") })),
    )
    .await;

    let (_, headers, _) =
        call_text(router.clone(), "/mem/inject", json!({ "query": "用户喜欢 Rust" })).await;
    let request_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .expect("X-Request-Id 缺失")
        .to_string();

    let (status, _) = call(
        router,
        "GET",
        &format!("/graph/activation/{request_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "X-Request-Id 应能反查激活轨迹");
}

#[tokio::test]
async fn inject_text_contains_recall_contents() {
    // 两个端点共享同一次召回逻辑，文本必须与球列表一致：
    // 不一致说明有人在其中一个端点里偷改了拼接规则。
    let router = make_router();
    call(
        router.clone(),
        "POST",
        "/mem/archive",
        Some(json!({ "turn": turn("s1", 0, "用户喜欢 Rust") })),
    )
    .await;

    let (_, _, text) = call_text(
        router.clone(),
        "/mem/inject",
        json!({ "query": "用户喜欢 Rust", "top_k": 5 }),
    )
    .await;
    let (_, body) = call(
        router,
        "POST",
        "/mem/recall",
        Some(json!({ "query": "用户喜欢 Rust", "top_k": 5 })),
    )
    .await;

    for m in body["memories"].as_array().expect("memories 缺失") {
        let content = m["content"].as_str().unwrap_or_default();
        if !content.is_empty() {
            assert!(
                text.contains(content),
                "inject 文本应包含 recall 的内容「{content}」，实际：{text}"
            );
        }
    }
}

// ============================================================
// 错误路径
// ============================================================

#[tokio::test]
async fn malformed_json_is_rejected() {
    let router = make_router();
    let req = Request::builder()
        .method("POST")
        .uri("/mem/archive")
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    let resp = router
        .oneshot(req)
        .await
        .unwrap();
    assert!(resp.status().is_client_error(), "非法 JSON 应为 4xx，实际 {}", resp.status());
}

// ============================================================
// /mem/correct
// ============================================================

#[tokio::test]
async fn correct_negate_marks_contested() {
    let router = make_router();
    let (_, stored) =
        call(router.clone(), "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, "用户住在杭州") }))).await;
    let id = stored["memory_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = call(
        router,
        "POST",
        "/mem/correct",
        Some(json!({
            "target": id,
            "action": "negate",
            "severity": 0.8,
            "reason": "用户说记错了",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "correct 失败：{body}");
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["status"].as_str(), Some("contested"));
}

#[tokio::test]
async fn correct_forget_hard_removes_ball() {
    let router = make_router();
    let (_, stored) =
        call(router.clone(), "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, "要忘掉的事") }))).await;
    let id = stored["memory_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = call(
        router.clone(),
        "POST",
        "/mem/correct",
        Some(json!({
            "target": id,
            "action": "forget",
            "hard": true,
            "reason": "用户要求彻底删除",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "correct 失败：{body}");
    assert!(body["status"].is_null(), "硬删后不应有状态");

    // 硬删后统计里不该再有这个球
    let (_, stats) = call(router, "GET", "/admin/stats", None).await;
    assert_eq!(stats["ball_total"], json!(0), "硬删后球数应为 0");
}

#[tokio::test]
async fn correct_rejects_malformed_target() {
    let router = make_router();
    let (status, _) = call(
        router,
        "POST",
        "/mem/correct",
        Some(json!({ "target": "not-an-id", "action": "negate", "severity": 0.5 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ============================================================
// /graph/*
// ============================================================

#[tokio::test]
async fn graph_snapshot_returns_nodes_and_edges() {
    let router = make_router();
    let turns: Vec<Value> = (0..5)
        .map(|i| turn("s1", i, &format!("第 {i} 条：缓存穿透用布隆过滤器挡住不存在的 key")))
        .collect();
    call(router.clone(), "POST", "/mem/archive_batch", Some(json!({ "turns": turns }))).await;

    let (status, body) = call(router, "GET", "/graph/snapshot", None).await;
    assert_eq!(status, StatusCode::OK, "snapshot 失败：{body}");
    let balls = body["balls"]
        .as_array()
        .expect("balls 缺失");
    assert_eq!(balls.len(), 5);
    assert_eq!(
        body["pipes"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(body["aggregates"]["ball_total"], json!(5));
    assert_eq!(body["truncated"], json!(false));
    assert!(
        body["layout_version"]
            .as_u64()
            .unwrap()
            > 0
    );

    // 每个球必须有三维坐标，且都在单位球内
    for b in balls {
        for k in ["x", "y", "z"] {
            let v = b[k].as_f64().expect("坐标缺失");
            assert!(v.abs() <= 1.0001, "坐标超出单位球：{v}");
        }
        assert!(
            b["id"]
                .as_str()
                .unwrap()
                .starts_with("ball_")
        );
    }
}

#[tokio::test]
async fn graph_snapshot_is_stable_across_calls() {
    // 同一张图两次快照的坐标必须一致——布局是确定性的。
    let router = make_router();
    call(
        router.clone(),
        "POST",
        "/mem/archive_batch",
        Some(json!({
            "turns": (0..6).map(|i| turn("s1", i, &format!("第 {i} 条：缓存穿透用布隆过滤器挡住不存在的 key"))).collect::<Vec<_>>()
        })),
    )
    .await;

    let (_, a) = call(router.clone(), "GET", "/graph/snapshot", None).await;
    let (_, b) = call(router, "GET", "/graph/snapshot", None).await;
    assert_eq!(a["balls"], b["balls"], "同一图两次快照坐标应一致");
}

#[tokio::test]
async fn graph_snapshot_honours_limit() {
    let router = make_router();
    call(
        router.clone(),
        "POST",
        "/mem/archive_batch",
        Some(json!({
            "turns": (0..10).map(|i| turn("s1", i, &format!("第 {i} 条：缓存穿透用布隆过滤器挡住不存在的 key"))).collect::<Vec<_>>()
        })),
    )
    .await;

    let (status, body) = call(router, "GET", "/graph/snapshot?limit=3", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["balls"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(body["truncated"], json!(true));
}

#[tokio::test]
async fn graph_layout_status_reports_readiness() {
    let router = make_router();
    // 布局未算时 ready=false
    let (status, body) = call(router.clone(), "GET", "/graph/layout/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ready"], json!(false));

    // 触发一次 snapshot 后布局就绪
    call(router.clone(), "GET", "/graph/snapshot", None).await;
    let (_, body) = call(router, "GET", "/graph/layout/status", None).await;
    assert_eq!(body["ready"], json!(true));
    assert_eq!(body["layout_version"], body["graph_version"]);
}

// ============================================================
// /graph/activation
// ============================================================

#[tokio::test]
async fn activation_trace_is_recorded_for_each_recall() {
    let router = make_router();
    call(router.clone(), "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, "用户喜欢 Rust") }))).await;

    let (_, recalled) =
        call(router.clone(), "POST", "/mem/recall", Some(json!({ "query": "用户喜欢 Rust", "top_k": 5 }))).await;
    let req_id = recalled["request_id"]
        .as_str()
        .expect("request_id 缺失");

    let (status, trace) = call(router, "GET", &format!("/graph/activation/{req_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "轨迹查询失败：{trace}");
    assert_eq!(trace["request_id"].as_str(), Some(req_id));
    assert_eq!(trace["query"].as_str(), Some("用户喜欢 Rust"));
    assert!(
        !trace["lit_balls"]
            .as_array()
            .unwrap()
            .is_empty(),
        "应至少点亮一个球"
    );
    assert!(
        !trace["start_balls"]
            .as_array()
            .unwrap()
            .is_empty(),
        "余弦 1.0 必有起始球"
    );
    assert_eq!(trace["max_depth"], json!(0), "只有一个球时最大跳数为 0");
}

#[tokio::test]
async fn activation_trace_404_for_unknown_id() {
    let router = make_router();
    let (status, _) = call(router, "GET", "/graph/activation/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recent_activations_lists_newest_first() {
    let router = make_router();
    call(router.clone(), "POST", "/mem/archive", Some(json!({ "turn": turn("s1", 0, "内容") }))).await;

    let (_, r1) = call(router.clone(), "POST", "/mem/recall", Some(json!({ "query": "内容" }))).await;
    let (_, r2) = call(router.clone(), "POST", "/mem/recall", Some(json!({ "query": "内容" }))).await;

    let (status, list) = call(router, "GET", "/graph/activation?n=5", None).await;
    assert_eq!(status, StatusCode::OK);
    let arr = list.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["request_id"], r2["request_id"], "新的在前");
    assert_eq!(arr[1]["request_id"], r1["request_id"]);
}

// ============================================================
// 前端静态资源
// ============================================================

#[tokio::test]
async fn frontend_is_served_when_configured() {
    // 建一个临时 dist，验证 SPA 回落：未命中的路径返回 index.html
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>dayu</html>").unwrap();

    let config = Arc::new(dayu_domain::types::Config::default());
    let backend = Arc::new(TestEmbeddingBackend::new(DIM));
    let store = tempfile::tempdir().unwrap();
    let reg = Registry::new(config, backend, store.path().to_path_buf(), Some(0.8)).unwrap();
    let router = api::router(Arc::new(reg), Some(dir.path().to_path_buf()));

    // 根路径
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("dayu"));

    // 未命中的前端路由回落到 index.html（不是 404）
    let resp = router
        .oneshot(
            Request::builder()
                .uri("/some/spa/route")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "SPA 路由应回落到 index.html");

    // API 仍可用
    let (status, _) = call(make_router(), "GET", "/admin/health", None).await;
    assert_eq!(status, StatusCode::OK);
}

// ============================================================
// /graph/stream（SSE）
// ============================================================

#[tokio::test]
async fn graph_stream_returns_event_stream() {
    let router = make_router();
    let resp = router
        .oneshot(
            Request::builder()
                .uri("/graph/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(ct.starts_with("text/event-stream"), "content-type 应为 SSE：{ct}");
}

/// 批量归档也要切分：两轮长文本 → 球数远大于 2。
#[tokio::test]
async fn batch_archive_chunks_long_turns() {
    let long = |tag: &str| {
        (0..40)
            .map(|i| format!("{tag}第{i}个要点讲的是完全不同的内容，涉及编号{i}的独立约束。"))
            .collect::<Vec<_>>()
            .join("")
    };
    let turns = vec![
        turn("s1", 0, &long("甲")),
        turn("s1", 1, &long("乙")),
    ];

    let router = make_router();
    let (status, body) = call(
        router.clone(),
        "POST",
        "/mem/archive_batch",
        Some(json!({ "turns": turns })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let ids = body["memory_ids"].as_array().expect("memory_ids 缺失");
    assert!(ids.len() > 2, "两轮长文本应切成多球，实际 {}", ids.len());

    // 整个会话连成一条链（chain_key = session_id）
    let (_, stats) = call(router, "GET", "/admin/stats", None).await;
    let balls = stats["ball_total"].as_u64().unwrap();
    let pipes = stats["pipe_count"].as_u64().unwrap();
    assert_eq!(balls, ids.len() as u64);
    assert_eq!(pipes, balls - 1, "同会话应连成一条链");
}

// ============================================================
// 链路 id（X-Request-Id）
// ============================================================

/// 与 `call` 同，但把响应头也返回——trace id 只在头上，body 里没有
async fn call_with_trace(
    router: axum::Router,
    uri: &str,
    body: Value,
    req_id: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap) {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(id) = req_id {
        req = req.header("x-request-id", id);
    }
    let resp = router
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .expect("请求失败");
    (resp.status(), resp.headers().clone())
}

fn trace_of(h: &axum::http::HeaderMap) -> String {
    h.get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn 客户端指定的_trace_id_原样回传() {
    let (status, h) = call_with_trace(
        make_router(),
        "/mem/recall",
        json!({ "query": "猫", "top_k": 5 }),
        Some("my-trace-001"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(trace_of(&h), "my-trace-001");
}

#[tokio::test]
async fn 未指定时服务端生成_trace_id() {
    let (status, h) = call_with_trace(
        make_router(),
        "/mem/recall",
        json!({ "query": "猫", "top_k": 5 }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(trace_of(&h).len(), 21, "QueryId 固定 21 字符");
}

#[tokio::test]
async fn 非法_trace_id_被拒绝并回落到自生成() {
    let too_long = "a".repeat(200);
    let (status, h) = call_with_trace(
        make_router(),
        "/mem/recall",
        json!({ "query": "猫", "top_k": 5 }),
        Some(&too_long),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(trace_of(&h).len(), 21, "超长值不采纳");
}

#[tokio::test]
async fn 同一轮多个请求共享_trace_id() {
    // 归档和召回在真实插件里属于同一轮，共用一个 id。
    // 这里验证「客户端传什么，服务端就回什么」——串联的前提。
    let (_, h1) = call_with_trace(
        make_router(),
        "/mem/archive",
        json!({ "turn": { "content": "用户喜欢猫", "role": "user", "session_id": "s1", "turn_idx": 0 } }),
        Some("round-42"),
    )
    .await;
    let (_, h2) = call_with_trace(
        make_router(),
        "/mem/recall",
        json!({ "query": "猫", "top_k": 5 }),
        Some("round-42"),
    )
    .await;
    assert_eq!(trace_of(&h1), "round-42");
    assert_eq!(trace_of(&h2), "round-42");
}
