//! 对外 DTO 与领域类型之间的转换
//!
//! 存在的理由：领域层的 `BallId(u64)` 不该直接出现在 HTTP 契约里。
//! 对外用 `ball_{id}` 前缀，好处是：
//! - 一眼能看出这是球而不是 session / turn
//! - 未来换内部 id 方案（如 UUID）时，HTTP 契约不变
//!
//! 解析失败不 panic：调用者拿到 `None`，由 handler 决定返回 404 还是忽略。

use dayu_domain::types::{BallId, Content, ContentStatus};

/// 球 id 的对外前缀
const BALL_PREFIX: &str = "ball_";

/// `BallId` → 对外字符串
pub fn encode_ball_id(id: BallId) -> String {
    format!("{BALL_PREFIX}{}", id.0)
}

/// 对外字符串 → `BallId`
///
/// 兼容两种写法：`ball_123` 与裸数字 `123`。裸数字是为了让评测 harness
/// 在过渡期不改代码也能跑——等 adapter 同步完成后可以只留前缀形式。
pub fn decode_ball_id(raw: &str) -> Option<BallId> {
    let digits = raw
        .strip_prefix(BALL_PREFIX)
        .unwrap_or(raw);
    digits
        .parse::<u64>()
        .ok()
        .map(BallId)
}

/// 从球的 `content_list` 里取对外展示的文本
///
/// 优先 `Active` 的内容；没有 `Active` 时退化为第一条（可能是 `Corrected`）。
/// 两者都没有说明球是空的——返回空串而不是 `None`，
/// 让调用方不必为「球存在但没内容」额外分支。
pub fn primary_content(contents: &[Content]) -> String {
    contents
        .iter()
        .find(|c| c.status == ContentStatus::Active)
        .or_else(|| contents.first())
        .map(|c| c.text.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ball_id_roundtrip_with_prefix() {
        let id = BallId(42);
        assert_eq!(encode_ball_id(id), "ball_42");
        assert_eq!(decode_ball_id("ball_42"), Some(id));
    }

    #[test]
    fn ball_id_accepts_bare_digits() {
        assert_eq!(decode_ball_id("42"), Some(BallId(42)));
    }

    #[test]
    fn ball_id_rejects_garbage() {
        assert_eq!(decode_ball_id("ball_"), None);
        assert_eq!(decode_ball_id("ball_abc"), None);
        assert_eq!(decode_ball_id(""), None);
    }
}
