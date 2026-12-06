//! 服务层错误类型
//!
//! 分层：`dayu-*` 库 crate 用 `thiserror` 暴露结构化错误，`dayu-mem-serve`
//! 是应用边界，负责把领域错误翻译成 HTTP 状态码。
//!
//! 响应体保持纯文本（与重构前一致）——评测 harness 只读状态码，
//! 人读错误消息。等 `/admin/*` 阶段再统一切 JSON。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

/// 服务层错误
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// 未归类的内部错误（存储、流动、嵌入等）
    #[error("{0}")]
    Internal(String),

    /// profile 不存在
    #[error("profile 不存在：{0}")]
    ProfileNotFound(String),

    /// 请求体无法解析
    #[error("请求体非法：{0}")]
    BadRequest(String),
}

impl ServeError {
    /// 从任意可显示错误构造内部错误
    pub fn internal(e: impl std::fmt::Display) -> Self {
        Self::Internal(e.to_string())
    }

    /// HTTP 状态码
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::ProfileNotFound(_) => StatusCode::NOT_FOUND,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
        }
    }
}

impl IntoResponse for ServeError {
    fn into_response(self) -> Response {
        // 500 必须落日志：客户端（mceval / 浏览器）只看到状态码，
        // 而内部错误的具体原因（存储、编码、invariant）全在这里。
        // 4xx 不打：那是调用方的错，日志会被刷屏。
        if self.status().is_server_error() {
            tracing::error!(status = %self.status(), error = %self, "请求失败");
        }
        (self.status(), self.to_string()).into_response()
    }
}

/// 便捷别名：handler 统一返回 `Result<T, ServeError>`
pub type ServeResult<T> = Result<T, ServeError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping() {
        assert_eq!(ServeError::internal("x").status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(ServeError::ProfileNotFound("p".into()).status(), StatusCode::NOT_FOUND);
        assert_eq!(ServeError::BadRequest("b".into()).status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn display_carries_original_message() {
        let e = ServeError::internal("存储：磁盘满");
        assert!(e.to_string().contains("磁盘满"));
    }
}
