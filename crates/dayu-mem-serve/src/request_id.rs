//! 请求链路标识：把一次对话里散落的 HTTP 调用串成一条日志
//!
//! 一轮对话会产生 4 个请求（归档用户消息 → 召回 → 归档模型回答 → 归档工具结果），
//! 它们分属不同 handler、不同连接。没有共同的 id，日志里就是四段孤立的记录，
//! 「这轮为什么注入了这个球」永远查不清。
//!
//! # 谁生成 id
//!
//! **客户端优先**。客户端知道「这几次调用属于同一轮」，服务端不知道——
//! 服务端只看到一个 POST 接一个 POST。
//!
//! 客户端不传时服务端兜底生成（`QueryId::new()`），并通过响应头回传，
//! 客户端记住后后续请求带上即可。这样任何客户端都能接入：
//! 会生成就用 `crypto.randomUUID()`，不会就什么都不做，服务端帮它串。
//!
//! # 为什么不用 `session_id` + `turn_idx` 拼
//!
//! 那是 dsh 专有的字段。pi 或别的宿主未必有会话概念，更未必有轮次编号。
//! 用它们拼 id 会把「能不能接入」绑死在宿主的具体实现上。
//! 一个 UUID 是任何语言都有的东西。

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use dayu_domain::types::QueryId;
use tracing::Instrument;

/// 请求链路标识
///
/// 由 `X-Request-Id` 头透传；头缺失或非法时回落到服务端生成的 [`QueryId`]。
#[derive(Clone, Debug)]
pub struct TraceId(pub String);

impl TraceId {
    /// 从请求头解析，缺失或非法时新生成
    ///
    /// 校验规则：可见 ASCII（不含空格），长度 ≤ 128。
    ///
    /// 为什么要校验：这个值会进日志、进响应头、进 `/graph/activation/{id}` 的路径。
    /// 空格会让 URL 拼接出错，非 ASCII 会让响应头构造失败（`HeaderValue::from_str` 直接报错）。
    /// 换行在 HTTP 层就被拒了，到不了这里，但一并挡掉不亏。
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let raw = headers
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(is_allowed));
        Self(QueryId::from_input(raw).0)
    }
}

/// 允许出现在 trace id 里的字符：字母数字 + `-_.:`
///
/// 白名单而非黑名单：这个值会进 URL 路径和日志，
/// 任何意料之外的字符都可能改变语义（`/` 改路径、`#` 截断、空格断词）。
fn is_allowed(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')
}

/// 给每个请求套一层带 `trace_id` 的 span，并把 id 回写到响应头
///
/// 用中间件而不是在每个 handler 里重复，是因为 `/mem/*` 有 6 个入口，
/// 逐个改签名既啰嗦又容易漏。挂在整个 router 上，新增端点自动获得能力。
pub async fn trace_middleware(mut req: Request, next: Next) -> Response {
    let id = TraceId::from_headers(req.headers());
    let started = std::time::Instant::now();

    // 请求体大小：反序列化的开销与它成正比，不带这个数就分不清
    // 「网络慢」和「JSON 解析慢」。`content-length` 缺失（chunked）时记 0。
    let req_bytes = req
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    let span = tracing::info_span!(
        "http",
        trace_id = %id.0,
        method = %req.method(),
        path = %req.uri().path(),
        req_bytes,
        // 这三个字段在 span 关闭时输出，不产生额外日志行。
        // `http_ms` 包住「反序列化 + 处理器 + 序列化」全部；
        // 处理器自己的分段耗时之和小于它，差值就是框架开销。
        // `embed_ms` 由 handler 用 `Span::current().record()` 回填。
        http_ms = tracing::field::Empty,
        embed_ms = tracing::field::Empty,
        resp_bytes = tracing::field::Empty,
    );
    req.extensions_mut()
        .insert(id.clone());

    let mut res = next.run(req).instrument(span.clone()).await;

    let resp_bytes = res
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    span.record("http_ms", started.elapsed().as_millis() as u64);
    span.record("resp_bytes", resp_bytes);

    // 回写：客户端没传时靠这个头拿到服务端生成的 id
    if let Ok(v) = HeaderValue::from_str(&id.0) {
        res.headers_mut()
            .insert(HeaderName::from_static("x-request-id"), v);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with(value: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(v) = value {
            h.insert("x-request-id", HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn 客户端给了就用客户端的() {
        let h = headers_with(Some("abc-123"));
        assert_eq!(TraceId::from_headers(&h).0, "abc-123");
    }

    #[test]
    fn 没给就自己生成() {
        let id = TraceId::from_headers(&HeaderMap::new()).0;
        assert_eq!(id.len(), 21, "QueryId 固定 21 字符");
    }

    #[test]
    fn 空串视为未提供() {
        let id = TraceId::from_headers(&headers_with(Some("   "))).0;
        assert_eq!(id.len(), 21);
    }

    #[test]
    fn 超长值被拒绝() {
        let long = "a".repeat(200);
        let id = TraceId::from_headers(&headers_with(Some(&long))).0;
        assert_eq!(id.len(), 21, "超过 128 字符一律回落到自生成");
    }

    #[test]
    fn 非法字符被拒绝() {
        // 含空格、路径分隔符、锚点符：`HeaderValue` 能构造，
        // 但拼进 URL 路径或日志会改变语义（`/` 改路径、`#` 截断、空格断词）
        for bad in ["a b", "a/b", "a#b"] {
            let id = TraceId::from_headers(&headers_with(Some(bad))).0;
            assert_eq!(id.len(), 21, "{bad:?} 应被拒绝");
        }
    }

    #[test]
    fn 常见_uuid_格式被接受() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(TraceId::from_headers(&headers_with(Some(uuid))).0, uuid);
    }
}
