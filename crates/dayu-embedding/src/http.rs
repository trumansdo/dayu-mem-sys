//! HttpBackend: OpenAI 兼容 HTTP API 嵌入后端
//!
//! 通过 HTTP 调用远程嵌入服务（如 Qwen3-Embedding-8B），
//! 使用 OpenAI 兼容的 /v1/embeddings 接口。
//! 仅在 `http` feature 启用时编译。

use async_trait::async_trait;
use dayu_domain::error::EmbeddingError;
use dayu_domain::traits::EmbeddingBackend;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// 探测维度时的最大尝试次数
///
/// 本地推理服务（LM Studio / Ollama）首次调用会触发模型冷加载：模型没进显存
/// 之前服务直接返回 400 `Failed to load model`，而不是排队等加载完。
/// 重试是唯一能让服务自愈的办法——多等几秒，比启动失败让人去手动 curl 一次强。
const PROBE_MAX_ATTEMPTS: u32 = 6;

/// 探测重试间隔（固定）
///
/// 固定间隔而不是指数退避：冷加载耗时集中在 3~10 秒，指数退避前几次间隔太短
/// （请求本身已经要几百毫秒），后期间隔太长（用户以为卡死）。
/// 6 次 × 3 秒 ≈ 15 秒窗口，足够 0.6B 级嵌入模型完成加载。
const PROBE_BACKOFF: Duration = Duration::from_secs(3);

/// 运行期嵌入请求遇到模型冷加载时的重试次数
///
/// 本地推理服务有 idle TTL（LM Studio 默认约 60 分钟），空闲后会把模型踢出显存。
/// 下一条请求会重新冷加载，又返回 400——长跑的服务一定会撞上。
/// 比探测少得多（探测是启动阶段可等，运行期每条请求都拖 9 秒不行）。
const EMBED_MAX_ATTEMPTS: u32 = 3;
const EMBED_BACKOFF: Duration = Duration::from_secs(3);

/// 单次请求的总超时
///
/// reqwest 默认不设超时，远端服务卡住时会一直等下去。60 秒覆盖冷加载
/// （0.6B 级模型 3~10 秒）并留出充足余量；超过这个时长基本可以判定
/// 服务端出了问题，让调用方拿到错误比无限阻塞好。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// 建连超时
///
/// 比总超时短得多：连不上就是连不上，没必要等 60 秒。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// HTTP 嵌入后端
///
/// 通过 OpenAI 兼容 API 调用远程嵌入模型。
pub struct HttpBackend {
    client: Client,
    /// API 基础 URL（如 http://10.89.188.246:8000/llmapi/v1）
    api_base: String,
    /// API Key
    api_key: String,
    /// 模型名称（如 Qwen3-Embedding-8B）
    model: String,
    dim: usize,
}

impl HttpBackend {
    /// 创建 HTTP 嵌入后端
    ///
    /// # 参数
    /// - `api_base`: API 基础 URL（尾随斜杠会被去掉）
    /// - `api_key`: API 密钥；空串表示不鉴权，此时不发 `Authorization` 头
    /// - `model`: 模型名称
    /// - `dim`: 嵌入维度（需与模型一致）
    pub fn new(api_base: &str, api_key: &str, model: &str, dim: usize) -> Self {
        Self {
            // 超时是必需的：远端服务卡住时（GPU 出错、模型换入换出）
            // reqwest 默认会一直等，整个 archive_turn 就挂死了。
            // 60 秒足够覆盖冷加载（0.6B 级模型约 3~10 秒）。
            client: Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .expect("reqwest client 构造不会失败"),
            // 用户经常把 api_base 写成 `http://x/v1/`，拼出来会变成
            // `http://x/v1//embeddings`——有些网关把双斜杠当不同路径返回 404。
            api_base: api_base.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            model: model.to_string(),
            dim,
        }
    }

    /// 是否配置了 API Key
    ///
    /// 空串是合法的（LM Studio / llama.cpp server 默认不鉴权），
    /// 但此时不能发 `Authorization: Bearer `——严格的网关会当成非法凭据拒掉。
    fn has_api_key(&self) -> bool {
        !self.api_key.trim().is_empty()
    }

    /// 探测远程模型的输出维度
    ///
    /// 向服务发一次最小请求（单条短文本），用返回向量长度作为维度。
    /// 配置未指定 `embedding_dim` 时由 init 阶段调用。
    ///
    /// 失败会重试（见 `PROBE_MAX_ATTEMPTS`）：本地推理服务的模型是懒加载的，
    /// 首次请求往往直接 400，重试几次等模型进显存即可成功。
    pub async fn probe_dimension(api_base: &str, api_key: &str, model: &str) -> Result<usize, EmbeddingError> {
        let probe = Self::new(api_base, api_key, model, 0);
        probe_with_retry(|| probe.embed_once("维度探测"), PROBE_MAX_ATTEMPTS, PROBE_BACKOFF).await
    }

    /// 执行一次 HTTP 嵌入请求（不重试）
    ///
    /// 重试由调用方决定：`request_embeddings` 对冷加载做运行期兜底，
    /// `probe_with_retry` 自己管探测重试。两层分开，避免 6×3 次退避叠成上百秒。
    async fn request_embeddings_once(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        if texts.is_empty() {
            return Ok(vec![]);
        }

        let url = format!("{}/embeddings", self.api_base);

        let body = EmbeddingRequest {
            model: self.model.clone(),
            input: texts.to_vec(),
        };

        let response = {
            let mut req = self
                .client
                .post(&url)
                .header("Content-Type", "application/json")
                .json(&body);
            if self.has_api_key() {
                req = req.header("Authorization", format!("Bearer {}", self.api_key));
            }
            req.send()
                .await
                .map_err(|e| EmbeddingError::InferenceFailed(format!("http request: {e}")))?
        };

        if !response.status().is_success() {
            let status = response.status();
            let text = response
                .text()
                .await
                .unwrap_or_default();
            return Err(EmbeddingError::InferenceFailed(format!("http {status}: {text}")));
        }

        let result: EmbeddingResponse = response
            .json()
            .await
            .map_err(|e| EmbeddingError::InferenceFailed(format!("parse response: {e}")))?;

        let mut embeddings: Vec<Vec<f32>> = result
            .data
            .into_iter()
            .map(|d| d.embedding)
            .collect();

        // L2 归一化
        for emb in &mut embeddings {
            l2_normalize(emb);
        }

        Ok(embeddings)
    }

    /// 单条嵌入（不重试），供探测循环使用
    async fn embed_once(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        self.request_embeddings_once(&[text.to_string()])
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| EmbeddingError::InferenceFailed("no embedding produced".into()))
    }

    /// 执行 HTTP 嵌入请求（带冷加载兜底重试）
    ///
    /// 只在「模型被卸载/正在加载」这类可恢复错误上重试。其他错误立即返回，
    /// 免得把配置写错、鉴权失败也拖成十几秒才报错。
    async fn request_embeddings(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        let mut last_err: Option<EmbeddingError> = None;

        for attempt_no in 1..=EMBED_MAX_ATTEMPTS {
            match self
                .request_embeddings_once(texts)
                .await
            {
                Ok(v) => {
                    if attempt_no > 1 {
                        tracing::info!(attempt = attempt_no, count = v.len(), "嵌入请求在模型重新加载后成功");
                    }
                    return Ok(v);
                }
                Err(e) if is_retryable(&e) && attempt_no < EMBED_MAX_ATTEMPTS => {
                    tracing::warn!(
                        attempt = attempt_no,
                        max = EMBED_MAX_ATTEMPTS,
                        wait_ms = EMBED_BACKOFF.as_millis() as u64,
                        error = %e,
                        "嵌入请求失败（模型可能被空闲卸载），稍后重试"
                    );
                    tokio::time::sleep(EMBED_BACKOFF).await;
                    last_err = Some(e);
                }
                Err(e) => return Err(e),
            }
        }

        Err(last_err.unwrap_or_else(|| EmbeddingError::InferenceFailed("嵌入请求重试耗尽".into())))
    }
}

/// 这个错误值不值得重试
///
/// 本地推理服务的冷加载错误长得不一样，但都含“加载模型”语义：
/// - LM Studio：`400 {"error":"Failed to load model ... Error: Error loading model."}`
/// - Ollama：`503 {"error":"model ... is loading"}`
///
/// 只匹配这几种子串，不能用笼统的 `contains("load")`——`payload too large` 也含 load。
fn is_retryable(e: &EmbeddingError) -> bool {
    let EmbeddingError::InferenceFailed(msg) = e else {
        return false;
    };
    let low = msg.to_lowercase();
    low.contains("failed to load model")
        || low.contains("error loading model")
        || low.contains("model is loading")
        || low.contains("http 503")
}

/// 带重试的探测循环
///
/// 与传输层解耦：`attempt` 只负责“发一次请求并返回向量”，重试策略在这里。
/// 这样测试可以注入假请求（无需起 HTTP 服务），也不用把重试逻辑复制一遍。
async fn probe_with_retry<F, Fut>(mut attempt: F, max_attempts: u32, backoff: Duration) -> Result<usize, EmbeddingError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Vec<f32>, EmbeddingError>>,
{
    let mut last_err = EmbeddingError::InferenceFailed("probe 未执行".into());

    for attempt_no in 1..=max_attempts {
        match attempt().await {
            Ok(emb) if !emb.is_empty() => {
                if attempt_no > 1 {
                    tracing::info!(attempt = attempt_no, dim = emb.len(), "嵌入维度探测成功");
                }
                return Ok(emb.len());
            }
            Ok(_) => {
                last_err = EmbeddingError::InferenceFailed("probe 返回空向量，无法确定维度".into());
            }
            Err(e) => last_err = e,
        }

        if attempt_no < max_attempts {
            tracing::warn!(
                attempt = attempt_no,
                max = max_attempts,
                wait_ms = backoff.as_millis() as u64,
                error = %last_err,
                "嵌入维度探测失败，可能是模型冷加载中，稍后重试"
            );
            tokio::time::sleep(backoff).await;
        }
    }

    Err(EmbeddingError::InferenceFailed(format!("探测 {max_attempts} 次仍失败（最后一次：{last_err}）")))
}

#[cfg(test)]
mod probe_retry_tests {
    use super::*;

    fn vec_of_dim(dim: usize) -> Vec<f32> {
        vec![0.0; dim]
    }

    #[tokio::test]
    async fn succeeds_first_try_without_retry() {
        let mut calls = 0;
        let dim = probe_with_retry(
            || {
                calls += 1;
                async { Ok(vec_of_dim(1024)) }
            },
            6,
            Duration::from_millis(1),
        )
        .await
        .expect("首次成功");
        assert_eq!(dim, 1024);
        assert_eq!(calls, 1, "首次成功不应重试");
    }

    #[tokio::test]
    async fn retries_until_model_becomes_ready() {
        let mut calls = 0;
        let dim = probe_with_retry(
            || {
                calls += 1;
                let n = calls;
                async move {
                    // 模拟 LM Studio 冷加载：前 3 次 400
                    if n <= 3 {
                        Err(EmbeddingError::InferenceFailed("http 400: Failed to load model".into()))
                    } else {
                        Ok(vec_of_dim(1024))
                    }
                }
            },
            6,
            Duration::from_millis(1),
        )
        .await
        .expect("第 4 次应成功");
        assert_eq!(dim, 1024);
        assert_eq!(calls, 4);
    }

    #[tokio::test]
    async fn gives_up_after_max_attempts() {
        let mut calls = 0;
        let err = probe_with_retry(
            || {
                calls += 1;
                async { Err::<Vec<f32>, _>(EmbeddingError::InferenceFailed("http 400: Failed to load model".into())) }
            },
            4,
            Duration::from_millis(1),
        )
        .await
        .expect_err("应当耗尽重试");
        assert_eq!(calls, 4, "应当正好尝试 max_attempts 次");
        let msg = err.to_string();
        assert!(msg.contains("探测 4 次仍失败"), "错误信息应带次数：{msg}");
    }

    #[tokio::test]
    async fn empty_vector_is_treated_as_failure() {
        let mut calls = 0;
        let err = probe_with_retry(
            || {
                calls += 1;
                async { Ok(Vec::<f32>::new()) }
            },
            3,
            Duration::from_millis(1),
        )
        .await
        .expect_err("空向量不能当成功");
        assert_eq!(calls, 3);
        assert!(
            err.to_string()
                .contains("空向量")
        );
    }
}

#[cfg(test)]
mod retryable_tests {
    use super::*;

    fn failed(msg: &str) -> EmbeddingError {
        EmbeddingError::InferenceFailed(msg.to_string())
    }

    #[test]
    fn lm_studio_cold_start_is_retryable() {
        assert!(is_retryable(&failed(
            "http 400 Bad Request: {\"error\":\"Failed to load model \\\"qwen3\\\". Error: Error loading model.\"}"
        )));
    }

    #[test]
    fn ollama_loading_is_retryable() {
        assert!(is_retryable(&failed("http 503: {\"error\":\"model is loading\"}")));
        assert!(is_retryable(&failed("http 503 Service Unavailable")));
    }

    #[test]
    fn payload_too_large_is_not_retryable() {
        // “load” 出现在 payload 里，但这是永久错误，重试无意义
        assert!(!is_retryable(&failed("http 400: payload too large")));
    }

    #[test]
    fn auth_and_config_errors_are_not_retryable() {
        assert!(!is_retryable(&failed("http 401: invalid api key")));
        assert!(!is_retryable(&failed("http 404: {\"error\":\"model not found\"}")));
    }
}

#[async_trait]
impl EmbeddingBackend for HttpBackend {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        let results = self
            .request_embeddings(&[text.to_string()])
            .await?;
        results
            .into_iter()
            .next()
            .ok_or_else(|| EmbeddingError::InferenceFailed("no embedding produced".into()))
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        self.request_embeddings(texts)
            .await
    }

    fn dimension(&self) -> usize {
        self.dim
    }
}

/// L2 归一化（原地）
fn l2_normalize(vec: &mut [f32]) {
    let norm: f32 = vec
        .iter()
        .map(|x| x * x)
        .sum::<f32>()
        .sqrt();
    if norm > 1e-12 {
        for x in vec.iter_mut() {
            *x /= norm;
        }
    }
}

// ============================================================
// OpenAI 兼容 API 类型
// ============================================================

#[derive(Serialize)]
struct EmbeddingRequest {
    model: String,
    input: Vec<String>,
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingData>,
}

#[derive(Deserialize)]
struct EmbeddingData {
    embedding: Vec<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用后端：连接信息从环境变量读取，不把内网地址与密钥写进仓库
    ///
    /// - `DAYU_HTTP_API_BASE`（如 `http://host:port/v1`）
    /// - `DAYU_HTTP_API_KEY`
    /// - `DAYU_HTTP_MODEL`（默认 `Qwen3-Embedding-8B`）
    /// - `DAYU_HTTP_DIM`（默认 4096）
    fn test_backend() -> HttpBackend {
        let api_base = std::env::var("DAYU_HTTP_API_BASE").unwrap_or_default();
        let api_key = std::env::var("DAYU_HTTP_API_KEY").unwrap_or_default();
        let model = std::env::var("DAYU_HTTP_MODEL").unwrap_or_else(|_| "Qwen3-Embedding-8B".to_string());
        let dim = std::env::var("DAYU_HTTP_DIM")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096);
        HttpBackend::new(&api_base, &api_key, &model, dim)
    }

    #[test]
    fn reports_dimension() {
        let backend = test_backend();
        assert_eq!(backend.dimension(), 4096);
    }

    // ---- 纯配置归一化，不需要真实服务 ----

    #[test]
    fn empty_api_key_means_no_auth_header() {
        // LM Studio / llama.cpp server 默认不鉴权。空串必须视为「不鉴权」，
        // 否则会发出 `Authorization: Bearer `（尾随空格），严格网关直接 400。
        assert!(!HttpBackend::new("http://x/v1", "", "m", 8).has_api_key());
        assert!(!HttpBackend::new("http://x/v1", "   ", "m", 8).has_api_key());
        assert!(HttpBackend::new("http://x/v1", "sk-abc", "m", 8).has_api_key());
    }

    #[test]
    fn trailing_slash_in_api_base_is_stripped() {
        // 用户常写成 `http://x/v1/`，不处理就会拼出 `http://x/v1//embeddings`，
        // 有些网关把双斜杠当不同路径返回 404。
        let a = HttpBackend::new("http://x/v1/", "k", "m", 8);
        let b = HttpBackend::new("http://x/v1", "k", "m", 8);
        assert_eq!(a.api_base, b.api_base);
        assert_eq!(a.api_base, "http://x/v1");
    }

    #[tokio::test]
    #[ignore = "requires DAYU_HTTP_API_BASE / DAYU_HTTP_API_KEY"]
    async fn embed_single_text() {
        let backend = test_backend();
        let emb = backend
            .embed("今天天气真好")
            .await
            .unwrap();
        assert_eq!(emb.len(), 4096);
        let norm: f32 = emb
            .iter()
            .map(|x| x * x)
            .sum::<f32>()
            .sqrt();
        assert!((norm - 1.0).abs() < 0.01, "L2 norm should be ~1, got {norm}");
    }

    #[tokio::test]
    #[ignore = "requires DAYU_HTTP_API_BASE / DAYU_HTTP_API_KEY"]
    async fn embed_batch() {
        let backend = test_backend();
        let texts: Vec<String> = vec!["你好".into(), "世界".into(), "测试".into()];
        let batch = backend
            .embed_batch(&texts)
            .await
            .unwrap();
        assert_eq!(batch.len(), 3);
        for emb in &batch {
            assert_eq!(emb.len(), 4096);
        }
    }

    #[tokio::test]
    #[ignore = "requires DAYU_HTTP_API_BASE / DAYU_HTTP_API_KEY"]
    async fn empty_batch_returns_empty() {
        let backend = test_backend();
        assert!(
            backend
                .embed_batch(&[])
                .await
                .unwrap()
                .is_empty()
        );
    }
}
