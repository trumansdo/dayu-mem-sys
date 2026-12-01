//! Rerank 后端可行性验证（GGUF cross-encoder）
//!
//! ```bash
//! # Qwen3-Reranker（chat template + Rank pooling，GGUF 自带分类头）
//! cargo run -p dayu-embedding --features gguf --example rerank_probe
//!
//! # bge-reranker-v2-m3（bert 架构，GGUF 不带分类头）
//! DAYU_RERANK_MODEL='E:\data\.lmstudio\gpustack\bge-reranker-v2-m3-GGUF\bge-reranker-v2-m3-FP16.gguf' \
//! DAYU_RERANK_STYLE=pair cargo run -p dayu-embedding --features gguf --example rerank_probe
//! ```
//!
//! # 两个模型的结构差异（从 GGUF 元数据读出来的）
//!
//! | 模型 | arch | pooling_type | classifier | 能用吗 |
//! |:--|:--|--:|:--|:--|
//! | Qwen3-Reranker-0.6B | qwen3 | **4 = Rank** | `['yes','no']` | ✅ 输出 2 维 logits |
//! | bge-reranker-v2-m3 | bert | 无 | **无** | ❌ 只有 [CLS] 的 1024 维 hidden state |
//!
//! 后者没有分类头，`embeddings_seq_ith` 拿不到标量分数，本 example 用
//! 「[CLS] 范数 sigmoid」凑一个相对信号——**实测这个凑法无效**（无关文档反而
//! 分最高），所以 bge 这个 GGUF 不能直接当 reranker 用。

use llama_cpp_2::context::params::{LlamaContextParams, LlamaPoolingType};
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use std::num::NonZeroU32;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy)]
enum Style {
    /// Qwen3-Reranker：chat template + Rank pooling
    Chat,
    /// bge-reranker：query[SEP]doc + Cls pooling
    Pair,
}

const DEFAULT_MODEL: &str =
    r"E:\data\.lmstudio\ggml-org\Qwen3-Reranker-0.6B-Q8_0-GGUF\qwen3-reranker-0.6b-q8_0.gguf";

/// Qwen3-Reranker 官方模板里的 web-search Instruct。
const INSTRUCT_WEB: &str =
    "Given a web search query, retrieve relevant passages that answer the query";

/// 记忆召回场景的 Instruct：doc 是用户过去说过的一句话，query 是现在的问题。
const INSTRUCT_MEMORY: &str = "Given a user question, retrieve the past memory entry that answers it";

/// Qwen3-Reranker 的 chat template（取自 GGUF 元数据 `tokenizer.chat_template.rerank`）。
///
/// `<think>` 空的 `</think>` 是 Qwen3 的非思考模式标记——不加它模型会进入
/// 思考模式、输出 `...` 而不是直接给 yes/no。
fn build_chat_prompt(query: &str, document: &str, instruct: &str) -> String {
    let mut s = String::new();
    s.push_str("<|im_start|>system\n");
    s.push_str("Judge whether the Document meets the requirements based on the Query and the Instruct provided. ");
    s.push_str("Note that the answer can only be \"yes\" or \"no\".<|im_end|>\n");
    s.push_str("<|im_start|>user\n");
    s.push_str("<Instruct>: ");
    s.push_str(instruct);
    s.push('\n');
    s.push_str("<Query>: ");
    s.push_str(query);
    s.push('\n');
    s.push_str("<Document>: ");
    s.push_str(document);
    s.push_str("<|im_end|>\n");
    s.push_str("<|im_start|>assistant\n<think>\n\n</think>\n\n");
    s
}

/// bge-reranker-v2-m3（bert 架构）：`query [SEP] doc` 拼接。
fn build_pair_prompt(query: &str, document: &str) -> String {
    format!("{query}</s></s>{document}")
}

fn score(
    model: &LlamaModel,
    backend: &LlamaBackend,
    query: &str,
    document: &str,
    style: Style,
    instruct: &str,
) -> Result<f32, Box<dyn std::error::Error>> {
    let prompt = match style {
        Style::Chat => build_chat_prompt(query, document, instruct),
        Style::Pair => build_pair_prompt(query, document),
    };
    let tokens: Vec<i32> = model
        .vocab()
        .tokenize(prompt.as_bytes(), false, false)
        .iter()
        .map(|t| t.0)
        .collect();
    if tokens.is_empty() {
        return Err("tokenize 为空".into());
    }

    let n = tokens.len();
    let params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new((n + 32) as u32))
        .with_n_seq_max(1)
        .with_n_batch(n as u32)
        .with_embeddings(true)
        .with_pooling_type(match style {
            Style::Chat => LlamaPoolingType::Rank,
            Style::Pair => LlamaPoolingType::Cls,
        });
    let mut ctx = model.new_context(backend, params)?;

    let mut batch = LlamaBatch::new(n, 1);
    for (i, &id) in tokens.iter().enumerate() {
        batch.add(
            llama_cpp_2::token::LlamaToken(id),
            i as i32,
            &[0],
            i == n - 1,
        )?;
    }
    ctx.decode(&mut batch)?;

    let out = ctx.embeddings_seq_ith(0)?;
    match style {
        Style::Chat => {
            if out.len() < 2 {
                return Err(format!("Rank 输出维度异常：{}（期望 ≥2）", out.len()).into());
            }
            let max = out.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            let ey = (out[0] - max).exp();
            let en = (out[1] - max).exp();
            Ok(ey / (ey + en))
        }
        Style::Pair => {
            // GGUF 没分类头，只能拿 [CLS] 的 hidden state 凑。实测无效，保留作对照。
            let norm: f32 = out.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm == 0.0 {
                return Ok(0.0);
            }
            let d = out.len() as f32;
            Ok(1.0 / (1.0 + (-norm / d.sqrt()).exp()))
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // llama.cpp 默认把 C 层日志打到 stderr，会把结果淹没。
    llama_cpp_2::send_logs_to_tracing(llama_cpp_2::LogOptions::default().with_logs_enabled(false));

    let path = std::env::var("DAYU_RERANK_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(DEFAULT_MODEL));
    let style = match std::env::var("DAYU_RERANK_STYLE").as_deref() {
        Ok("pair") => Style::Pair,
        _ => Style::Chat,
    };
    let instruct = match std::env::var("DAYU_RERANK_INSTRUCT").as_deref() {
        Ok("memory") => INSTRUCT_MEMORY,
        _ => INSTRUCT_WEB,
    };

    eprintln!("[style] {style:?}");
    eprintln!("[instruct] {instruct}");
    eprintln!("[load] {}", path.display());
    let backend = LlamaBackend::init()?;
    let model = LlamaModel::load_from_file(
        &backend,
        &path,
        &dayu_embedding::gguf::model_params(dayu_domain::GpuLayers::Auto),
    )?;
    eprintln!(
        "[model] n_embd={} n_layer={}",
        model.n_embd(),
        model.n_layer()
    );

    let query = "网关返回 502 是什么原因";
    let cases: &[(&str, &str)] = &[
        ("高相关", "HTTP 502 是网关错误，说明上游服务返回了无效响应"),
        (
            "强干扰（同领域细节不同）",
            "HTTP 504 是网关超时，说明上游服务没在时限内响应",
        ),
        ("无关", "记忆的遗忘曲线遵循指数衰减，与访问间隔有关"),
        ("措辞改写", "反向代理转发时后端给了坏数据，前端看到什么错误码"),
    ];

    println!("\nquery = {query}\n");
    println!("{:<28} {:>8}  doc", "case", "score");
    println!("{}", "-".repeat(72));
    let mut scores = Vec::new();
    for (label, doc) in cases {
        let s = score(&model, &backend, query, doc, style, instruct)?;
        scores.push(s);
        println!("{label:<28} {s:>8.4}  {doc}");
    }
    println!(
        "\n区分度：高相关 - 强干扰 = {:.4}；高相关 - 无关 = {:.4}",
        scores[0] - scores[1],
        scores[0] - scores[2]
    );

    let a = score(&model, &backend, query, cases[0].1, style, instruct)?;
    let b = score(&model, &backend, cases[0].1, query, style, instruct)?;
    println!("对称性：q→d = {a:.4}  d→q = {b:.4}  差 = {:.4}", (a - b).abs());

    Ok(())
}
