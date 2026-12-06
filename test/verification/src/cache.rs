//! 向量缓存（JSONL，append-only）
//!
//! ```text
//! 第 1 行  {"_meta": {backend, model, dim, dataset, sourceHash, preprocess, normalize, createdAt}}
//! 第 2 行~ {"h": "<sha1(text)>", "v": [f32…]}
//! ```
//!
//! ## 为什么 append-only
//!
//! 旧实现每批（chunk=64）把整个对象 `JSON.stringify` 重写一遍：7554 条缓存
//! 要写约 28 GB，10 万条要写约 3.9 TB。append-only 只写新增的那部分。
//!
//! ## 为什么第 1 行必须是 meta
//!
//! 缓存是「同一文本在同一嵌入配置下的向量」这个断言。没有这条断言，换个模型
//! 但沿用同名文件就会读到错的向量——而这种情况不会报错，只会让测量结果静默失真。
//! 所以身份不匹配时**直接报错，不静默重算**：静默重算会花几十分钟或几十美元，
//! 而且等于在你不知道的情况下换了测量条件。
//!
//! 这个模块只被 `harness` 调用。生产代码（`crates/**`）不读任何缓存文件。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// 参与身份校验的字段。少一个都会让「换配置沿用旧缓存」变得可能。
pub const META_KEYS: [&str; 7] = [
    "backend",
    "model",
    "dim",
    "dataset",
    "sourceHash",
    "preprocess",
    "normalize",
];

/// 缓存身份。所有字段都参与校验。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheMeta {
    pub backend: String,
    pub model: String,
    pub dim: usize,
    pub dataset: String,
    #[serde(rename = "sourceHash")]
    pub source_hash: String,
    pub preprocess: String,
    pub normalize: String,
    #[serde(rename = "createdAt", default)]
    pub created_at: String,
}

impl CacheMeta {
    /// 当前代码约定的预处理与归一化。改这两项等于换了向量空间，旧缓存必须失效。
    pub fn new(
        backend: impl Into<String>,
        model: impl Into<String>,
        dim: usize,
        dataset: impl Into<String>,
        source_hash: impl Into<String>,
    ) -> Self {
        Self {
            backend: backend.into(),
            model: model.into(),
            dim,
            dataset: dataset.into(),
            source_hash: source_hash.into(),
            preprocess: "none".to_string(),
            normalize: "l2".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// 逐字段比较，返回不一致的字段名
    pub fn diff(&self, other: &CacheMeta) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.backend != other.backend {
            out.push("backend");
        }
        if self.model != other.model {
            out.push("model");
        }
        if self.dim != other.dim {
            out.push("dim");
        }
        if self.dataset != other.dataset {
            out.push("dataset");
        }
        if self.source_hash != other.source_hash {
            out.push("sourceHash");
        }
        if self.preprocess != other.preprocess {
            out.push("preprocess");
        }
        if self.normalize != other.normalize {
            out.push("normalize");
        }
        out
    }

    fn describe(&self) -> String {
        format!(
            "backend={} / model={} / dim={} / dataset={} / sourceHash={} / preprocess={} / normalize={}",
            self.backend,
            self.model,
            self.dim,
            self.dataset,
            &self.source_hash[..self.source_hash.len().min(8)],
            self.preprocess,
            self.normalize
        )
    }
}

/// 缓存文件的行格式
#[derive(Debug, Deserialize)]
struct Row {
    #[serde(default)]
    _meta: Option<CacheMeta>,
    #[serde(default)]
    h: Option<String>,
    #[serde(default)]
    v: Option<Vec<f32>>,
}

/// 打开的缓存
pub struct Cache {
    pub path: PathBuf,
    pub meta: CacheMeta,
    vectors: HashMap<String, Vec<f32>>,
}

impl Cache {
    /// 打开缓存并校验身份。文件不存在则创建并写 meta 头。
    pub fn open(path: PathBuf, expected: CacheMeta) -> Result<Self> {
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("创建缓存目录 {} 失败", parent.display()))?;
            }
            let header = serde_json::to_string(&serde_json::json!({ "_meta": &expected }))?;
            let mut f = std::fs::File::create(&path)
                .with_context(|| format!("创建缓存文件 {} 失败", path.display()))?;
            writeln!(f, "{header}")?;
            return Ok(Self {
                path,
                meta: expected,
                vectors: HashMap::new(),
            });
        }

        let file = std::fs::File::open(&path)
            .with_context(|| format!("打开缓存 {} 失败", path.display()))?;
        let reader = BufReader::new(file);
        let mut meta: Option<CacheMeta> = None;
        let mut vectors = HashMap::new();

        for (idx, line) in reader.lines().enumerate() {
            let line = line.with_context(|| format!("读缓存 {} 第 {} 行失败", path.display(), idx + 1))?;
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let row: Row = serde_json::from_str(line).with_context(|| {
                format!("向量缓存损坏（{} 第 {} 行）", path.display(), idx + 1)
            })?;
            match (row._meta, row.h, row.v) {
                (Some(m), None, None) => {
                    if idx != 0 {
                        bail!(
                            "向量缓存损坏（{}）：_meta 必须且只能在第 1 行，实际在第 {} 行",
                            path.display(),
                            idx + 1
                        );
                    }
                    meta = Some(m);
                }
                (None, Some(h), Some(v)) => {
                    vectors.insert(h, v);
                }
                _ => bail!(
                    "向量缓存损坏（{} 第 {} 行）：既不是 _meta 也不是 {{h,v}}",
                    path.display(),
                    idx + 1
                ),
            }
        }

        let meta = meta.with_context(|| {
            format!(
                "向量缓存损坏（{}）：文件存在但没有 _meta 头。\
                 删掉它重算，或检查是否被其他程序写过。",
                path.display()
            )
        })?;

        let diff = meta.diff(&expected);
        if !diff.is_empty() {
            bail!(
                "向量缓存身份不匹配：{}\n  \
                 缓存  {}\n  \
                 当前  {}\n\
                 不一致的字段：{}\n\
                 换 profile 名，或删掉这个缓存文件重算。",
                path.display(),
                meta.describe(),
                expected.describe(),
                diff.join(", ")
            );
        }

        Ok(Self {
            path,
            meta,
            vectors,
        })
    }

    pub fn get(&self, text: &str) -> Option<&Vec<f32>> {
        self.vectors.get(&hash_text(text))
    }

    pub fn contains(&self, text: &str) -> bool {
        self.vectors.contains_key(&hash_text(text))
    }

    pub fn len(&self) -> usize {
        self.vectors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.vectors.is_empty()
    }

    /// 追加一批向量。一次 write，不全量重写。
    ///
    /// 十万级语料中途失败也只丢最后一批，不必全部重算——这是 append-only 的
    /// 主要收益，比省磁盘更重要。
    pub fn append(&mut self, entries: &[(String, Vec<f32>)]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut buf = String::with_capacity(entries.len() * 512);
        for (text, v) in entries {
            let h = hash_text(text);
            let row = serde_json::to_string(&serde_json::json!({ "h": h, "v": v }))?;
            buf.push_str(&row);
            buf.push('\n');
            self.vectors.insert(h, v.clone());
        }
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .with_context(|| format!("追加写缓存 {} 失败", self.path.display()))?;
        f.write_all(buf.as_bytes())?;
        Ok(())
    }
}

/// 文本 → 缓存键。
///
/// 用 sha1 而非 `DefaultHasher`：必须与既有 cjs 缓存文件一致，
/// 否则升级到 Rust 版会把已有缓存全部视为未命中，几十分钟白跑。
pub fn hash_text(text: &str) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(text.as_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(40);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 供离线分析直接读（不需要身份校验）
pub fn load_vectors(path: &Path) -> Result<HashMap<String, Vec<f32>>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("打开缓存 {} 失败", path.display()))?;
    let mut vectors = HashMap::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row: Row = serde_json::from_str(line)?;
        if let (Some(h), Some(v)) = (row.h, row.v) {
            vectors.insert(h, v);
        }
    }
    Ok(vectors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        // 不能用 `{:?}` 格式化 ThreadId——它在 Windows 上带括号（`ThreadId(2)`），
        // 括号是文件名非法字符，`File::create` 会报 os error 5（拒绝访问）。
        // 用进程内自增序号保证唯一。
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "dayu-cache-test-{}-{}.jsonl",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn meta() -> CacheMeta {
        CacheMeta::new("gguf", "bge-m3", 512, "main", "a46f982a1234")
    }

    #[test]
    fn hash_is_stable_and_hex() {
        let h = hash_text("hello");
        assert_eq!(h.len(), 40);
        assert_eq!(h, hash_text("hello"));
        assert_ne!(h, hash_text("hellp"));
        // 与 cjs 侧 crypto.createHash('sha1').update('hello').digest('hex') 一致
        assert_eq!(h, "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d");
    }

    #[test]
    fn open_creates_header() {
        let p = tmp();
        let c = Cache::open(p.clone(), meta()).unwrap();
        assert!(c.is_empty());
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("_meta"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn append_then_reopen() {
        let p = tmp();
        {
            let mut c = Cache::open(p.clone(), meta()).unwrap();
            c.append(&[("a".into(), vec![1.0, 2.0])]).unwrap();
        }
        let c = Cache::open(p.clone(), meta()).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c.get("a").unwrap(), &vec![1.0, 2.0]);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn identity_mismatch_errors() {
        let p = tmp();
        {
            let mut c = Cache::open(p.clone(), meta()).unwrap();
            c.append(&[("a".into(), vec![1.0])]).unwrap();
        }
        let mut other = meta();
        other.dim = 1024;
        // 用 match 而不是 unwrap_err：Cache 持有 File，不实现 Debug，
        // 为了一个断言给它 derive(Debug) 不值得。
        let err = match Cache::open(p.clone(), other) {
            Ok(_) => panic!("身份不一致时应当报错"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("身份不匹配"), "实际: {err}");
        assert!(err.contains("dim"), "实际: {err}");
        let _ = std::fs::remove_file(&p);
    }
}
