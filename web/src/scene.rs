//! Three.js 场景的 Rust 绑定
//!
//! 与 `js/scene.js` 一一对应。所有几何/材质逻辑都在 JS 侧，
//! Rust 只负责把快照数据序列化成 `JsValue` 传过去。
//!
//! 这样分工的理由：Three.js 的 API 面极宽，逐条绑到 Rust 会产生
//! 几百行胶水；而数据形状是稳定的几个数组。边界画在「数据」而非「API」上。

use serde::Serialize;
use wasm_bindgen::prelude::*;
/// 传给 JS 的球数据
#[derive(Serialize)]
pub struct BallIn {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub size: f64,
    pub size_effective: f64,
    pub lit_count: u64,
    pub status: String,
}

/// 传给 JS 的管道数据
#[derive(Serialize)]
pub struct PipeIn {
    pub a: String,
    pub b: String,
    pub w: f64,
}

#[wasm_bindgen(module = "/js/scene.js")]
extern "C" {
    #[wasm_bindgen(js_name = initScene)]
    fn init_scene(canvas: &web_sys::HtmlCanvasElement);

    #[wasm_bindgen(js_name = setGraph)]
    fn set_graph(balls: JsValue, pipes: JsValue);

    #[wasm_bindgen(js_name = resize)]
    fn resize_scene(canvas: &web_sys::HtmlCanvasElement);

    #[wasm_bindgen(js_name = disposeScene)]
    fn dispose_scene();

    #[wasm_bindgen(js_name = highlightBalls)]
    fn highlight_balls(ball_ids: JsValue, duration_ms: f64);

    #[wasm_bindgen(js_name = selectBall)]
    fn select_ball_js(id: Option<String>);

    #[wasm_bindgen(js_name = clearHighlight)]
    fn clear_highlight();

    #[wasm_bindgen(js_name = onPick)]
    fn on_pick(cb: &js_sys::Function);
}

/// 初始化场景
pub fn init(canvas: &web_sys::HtmlCanvasElement) {
    init_scene(canvas);
}

/// 更新图数据
///
/// 序列化失败时静默跳过并打日志：可视化坏了不该让页面白屏。
pub fn set_graph_data(balls: &[BallIn], pipes: &[PipeIn]) {
    let b = match serde_wasm_bindgen::to_value(balls) {
        Ok(v) => v,
        Err(e) => {
            leptos::logging::error!("球数据序列化失败：{e}");
            return;
        }
    };
    let p = match serde_wasm_bindgen::to_value(pipes) {
        Ok(v) => v,
        Err(e) => {
            leptos::logging::error!("管道数据序列化失败：{e}");
            return;
        }
    };
    set_graph(b, p);
}

/// 画布尺寸变化
pub fn resize(canvas: &web_sys::HtmlCanvasElement) {
    resize_scene(canvas);
}

/// 释放 GPU 资源
///
/// 页面卸载或重建场景时调用。当前单页工具不会重建，保留给 S10 的
/// 多视图切换用。
#[allow(dead_code)]
pub fn dispose() {
    dispose_scene();
}

/// 高亮一批球
///
/// `duration_ms = 0` 表示一直保留，直到下一次 [`clear`]。
#[allow(dead_code)]
pub fn highlight(ids: &[String], duration_ms: f64) {
    match serde_wasm_bindgen::to_value(ids) {
        Ok(v) => highlight_balls(v, duration_ms),
        Err(e) => leptos::logging::error!("高亮数据序列化失败：{e}"),
    }
}

/// 清除高亮
#[allow(dead_code)]
pub fn clear() {
    clear_highlight();
}

/// 选中单颗球（点击）
///
/// 与 [`highlight`] 的区别：选中会叠加脉冲外壳与行星环，并把其余球压暗；
/// 高亮只提亮一批球，不改全局亮度。点击是「聚焦一颗」，召回是「看一批」。
pub fn select(id: Option<&str>) {
    select_ball_js(id.map(|s| s.to_string()));
}

/// 注册点击拾取回调
///
/// 回调是 `Fn(String)` 而不是把整张图传回 Rust：点击只需要一个 id，
/// 详情从 `/api/balls/{id}` 拉，避免在 JS 与 wasm 之间来回序列化大对象。
pub fn set_pick_callback(cb: impl Fn(String) + 'static) {
    let closure = Closure::<dyn Fn(String)>::new(cb);
    on_pick(closure.as_ref().unchecked_ref());
    // 回调存活到页面卸载：场景本身也是单例，泄漏一个有界闭包可以接受。
    // 若将来要支持注销，把 closure 存进 `thread_local` 并在那里 `drop`。
    closure.forget();
}
