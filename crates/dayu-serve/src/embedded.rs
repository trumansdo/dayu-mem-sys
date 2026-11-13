//! 单文件嵌入的前端资源
//!
//! `embedded-frontend` feature 开启时，`web/dist` 在编译期被塞进二进制，
//! 运行时不再依赖磁盘上的目录——单 exe 拷到任意机器都能打开界面。
//!
//! 关掉 feature 时本模块整块不参与编译，二进制里一个字节的静态资源都没有。
//! 评测场景（`eval` 预设）本来就不挂前端，没必要为此多背 5MB。

use axum::{
    body::Body,
    http::{header, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

/// 编译期把 `web/dist` 整个目录嵌进来
///
/// `folder` 的基准目录就是 crate 根（`crates/dayu-serve/`），
/// 不是进程工作目录，所以 `../../web/dist` 在哪儿调 cargo 都解析到同一处。
#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct Assets;

/// SPA 静态资源处理器
///
/// 命中文件直接返回；未命中的路径回落 `index.html`，让前端路由接管。
/// 回落本身也可能失败——`dist` 没构建时嵌入的是空目录，此时返回 503
/// 并提示怎么构建，而不是 404 让人以为是路径写错了。
pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };

    if let Some(res) = asset(path) {
        return res;
    }
    if let Some(res) = asset("index.html") {
        return res;
    }

    (
        StatusCode::SERVICE_UNAVAILABLE,
        "前端资源未嵌入：请先在 web/ 下执行 `trunk build --release` 再重新编译",
    )
        .into_response()
}

/// 取一个资源并包装成响应
fn asset(path: &str) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    Some(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime.as_ref())
            // 文件名不带内容哈希，长缓存会让用户看不到更新
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::from(file.data))
            .ok()?,
    )
}
