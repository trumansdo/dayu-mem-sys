//! 冒烟层：有断言、可进 CI、失败即红
//!
//! 与 `bench` 的分工：冒烟回答「对不对」，基准回答「多快多准」。
//! 冒烟场景全部通过 `[assert].require_checks = true` 让 runner 参与判定。

pub mod merge_smoke;
pub mod probe;
pub mod smoke;
