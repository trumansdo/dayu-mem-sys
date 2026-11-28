//! 大禹测试语料生成。
//!
//! 三层分工（对应 `docs/19-测试语料生成方案.md` 第一节）：
//!
//! | 层 | 模块 | 职责 |
//! |:--|:--|:--|
//! | 结构 | [`recipe`] + [`skeleton`] | 配方决定 turn 数与单元角色，骨架渲染文本并记录字节范围 |
//! | 文本 | [`fill`] | 可选的自然度增强 + 序列化成 [`schema::Corpus`] |
//! | 校验 | [`validate`] | 四层检查，`evidence` 子串是最关键的硬约束 |
//!
//! 设计约束：`evidence` 必须是 `content` 的**逐字子串**。
//! 这不是事后校验能补救的——所以 [`fill::emit`] 直接按单元范围截取，
//! 从构造上就成立，[`validate`] 只做复核。

pub mod fill;
pub mod longtext;
pub mod recipe;
pub mod scenario;
pub mod schema;
pub mod skeleton;
pub mod validate;
