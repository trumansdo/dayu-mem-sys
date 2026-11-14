//! 大禹水利记忆网络 · 可视化前端（Leptos CSR）
//!
//! 只做三件事：
//! 1. 拉 `/graph/snapshot` 拿到球与管道的坐标
//! 2. 把球画出来（S6 先只画数量与统计，Three.js 在 S7 接入）
//! 3. 侧栏显示统计与最近的流动轨迹
//!
//! 刻意不引入路由与服务端渲染：这是一个本地单页工具，
//! SSR 的唯一价值（首屏直出、SEO）在这里等于零。

mod api;
mod app;
mod scene;

use leptos::prelude::*;

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(app::App);
}
