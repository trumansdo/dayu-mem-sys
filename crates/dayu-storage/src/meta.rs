//! 库元数据与嵌入模型指纹（`docs/02` 条目 6.8）
//!
//! TriviumDB 的维度是**库文件级**的（`Database::open(path, dim)` 时确定，
//! 之后不可变），所以维度不匹配有明确报错。但有一类情况它拦不住：
//!
//! ```text
//! pizza-embed-zh-small  → 512 维
//! bge-small-zh-v1.5     → 512 维
//! ```
//!
//! 维度一样，向量空间毫无关系。混进去算出的余弦「看起来正常、语义全错」，
//! 而且没有任何报错——比维度不匹配危险得多。同理还有归一化方式：
//! 同一模型 L2 归一化前后是两个不同的空间。
//!
//! 所以库旁边存一份 `{db}.meta.json`，记录「这个库的向量是谁算的」：
//!
//! ```json
//! {
//!   "schema": 1,
//!   "model_id": "infinilabs/pizza-embed-zh-small-v1",
//!   "dim": 512,
//!   "normalized": true,
//!   "fingerprint": "sha256:9f3a...",
//!   "created_at": "2026-11-11T15:00:00Z"
//! }
//! ```
//!
//! **指纹不写进文件名**：切模型要改名会让配置、CLI、测试全跟着变；而且
//! 模型文件被悄悄替换时，文件名还写着旧指纹，比不写更误导。
//!
//! **指纹不自动推断**：算模型文件哈希会因量化版本（fp32/fp16/int8）、
//! 重新下载而误报，且要读 GB 级文件。模型标识必须显式声明——猜错比不猜更糟。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 元数据文件当前 schema 版本
pub const META_SCHEMA: u32 = 1;

/// 元数据读写错误
///
/// 用具名类型而不是 `String`：调用方（CLI / serve）要能 `?` 到自己的错误类型，
/// 而 `String` 不实现 `std::error::Error`，无法参与错误转换。
#[derive(Debug)]
pub enum MetaError {
    /// 文件读写失败
    Io {
        /// 出错的路径
        path: String,
        /// 底层错误
        source: std::io::Error,
    },
    /// JSON 解析失败（文件被手工改坏）
    Parse {
        /// 出错的路径
        path: String,
        /// 底层错误
        source: serde_json::Error,
    },
    /// JSON 序列化失败（不该发生：结构体全是可序列化类型）
    Serialize(serde_json::Error),
}

impl std::fmt::Display for MetaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "元数据读写失败 {path}：{source}"),
            Self::Parse { path, source } => write!(f, "元数据解析失败 {path}：{source}"),
            Self::Serialize(source) => write!(f, "元数据序列化失败：{source}"),
        }
    }
}

impl std::error::Error for MetaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            Self::Serialize(source) => Some(source),
        }
    }
}

/// 库元数据
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreMeta {
    /// schema 版本，用于未来迁移
    pub schema: u32,
    /// 嵌入模型的规范化标识（用户显式配置，不由程序推断）
    pub model_id: String,
    /// 向量维度
    pub dim: usize,
    /// 是否做了 L2 归一化
    pub normalized: bool,
    /// 指纹：`sha256(model_id|dim|normalized)`
    pub fingerprint: String,
    /// 创建时间（RFC 3339）
    pub created_at: String,
}

impl StoreMeta {
    /// 按模型参数构造（自动算指纹）
    pub fn new(model_id: impl Into<String>, dim: usize, normalized: bool) -> Self {
        let model_id = model_id.into();
        let fingerprint = fingerprint_of(&model_id, dim, normalized);
        Self {
            schema: META_SCHEMA,
            model_id,
            dim,
            normalized,
            fingerprint,
            created_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// 指纹算法
///
/// 不含模型文件内容——只标识「逻辑上的向量空间」。同一模型的不同量化版本
/// 语义几乎一致，不该被判为不同空间。
///
/// 不含 `created_at`：同一份模型参数任何时候算出来都该一样。
pub fn fingerprint_of(model_id: &str, dim: usize, normalized: bool) -> String {
    format!("sha256:{}", sha256_hex(format!("{model_id}|{dim}|{normalized}").as_bytes()))
}

/// 打开库时与元数据比对的结果
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetaCheck {
    /// 元数据一致，正常使用
    Match,
    /// 库是空的、没有 meta 文件：首次创建，可以安全写入
    Missing,
    /// 库里有数据但没有 meta 文件：来源不明，必须显式认领
    ///
    /// 这不是「旧库兼容」而是**危险信号**：一个用 pizza 建的库被复制到别处
    /// 丢了 meta，用 bge-small 打开时维度都是 512、校验会通过，之后所有
    /// 检索都是错的且查不出原因。所以有数据的库必须由人声明「它是谁建的」。
    MissingButNotEmpty,
    /// 不一致：必须迁移
    Mismatch {
        /// 库里记录的模型
        stored: String,
        /// 当前配置的模型
        current: String,
    },
}

/// 读取元数据；文件不存在返回 `Ok(None)`
pub fn read_meta(db_path: &str) -> Result<Option<StoreMeta>, MetaError> {
    let path = meta_path(db_path);
    if !path.exists() {
        return Ok(None);
    }
    let shown = path.display().to_string();
    let text = std::fs::read_to_string(&path).map_err(|source| MetaError::Io {
        path: shown.clone(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| MetaError::Parse { path: shown, source })
}

/// 写入元数据（覆盖）
pub fn write_meta(db_path: &str, meta: &StoreMeta) -> Result<(), MetaError> {
    let path = meta_path(db_path);
    let text = serde_json::to_string_pretty(meta).map_err(MetaError::Serialize)?;
    std::fs::write(&path, text).map_err(|source| MetaError::Io {
        path: path.display().to_string(),
        source,
    })
}

/// 删除元数据（迁移完成后清理旧库用）
pub fn remove_meta(db_path: &str) -> std::io::Result<()> {
    let path = meta_path(db_path);
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// 元数据文件路径：`{db}.meta.json`
///
/// 用 `PathBuf::set_file_name` 而不是字符串拼接——库路径可能带尾斜杠、
/// Windows 反斜杠、或者文件名本身含点号，字符串拼接会在这些边界上产生
/// `dayu.tdb/.meta.json` 这类畸形路径。
///
/// 为什么 meta 必须与库文件同目录：**库与 meta 是一个存储单元**。
/// 复制、移动、打包备份时两者必须一起走，否则指纹校验就失效了。
pub fn meta_path(db_path: &str) -> PathBuf {
    let mut path = PathBuf::from(db_path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "store".to_string());
    path.set_file_name(format!("{name}.meta.json"));
    path
}

/// 比对库元数据与当前配置
///
/// - 无 meta 且库为空 → `Missing`（首次创建，可安全写入）
/// - 无 meta 但库里有数据 → `MissingButNotEmpty`（来源不明，必须显式认领）
/// - 指纹一致 → `Match`
/// - 指纹不符 → `Mismatch`（维度可能相同，但向量空间不同）
pub fn check_meta(
    db_path: &str,
    expected: &StoreMeta,
    has_data: bool,
) -> Result<MetaCheck, MetaError> {
    match read_meta(db_path)? {
        None if has_data => Ok(MetaCheck::MissingButNotEmpty),
        None => Ok(MetaCheck::Missing),
        Some(stored) => {
            if stored.fingerprint == expected.fingerprint {
                Ok(MetaCheck::Match)
            } else {
                Ok(MetaCheck::Mismatch {
                    stored: format!("{} ({}d, norm={})", stored.model_id, stored.dim, stored.normalized),
                    current: format!(
                        "{} ({}d, norm={})",
                        expected.model_id, expected.dim, expected.normalized
                    ),
                })
            }
        }
    }
}

/// 删除一个库的全部文件（迁移完成后用）
///
/// TriviumDB 一个库实际由多个文件组成：`.tdb`（主库）、`.vec`（向量索引）、
/// `.wal`（预写日志）、`.pld.*`（payload 分片）、`.flush_ok`、`.lock`、
/// 以及 dayu 自己加的 `.gver`、`.meta.json`。
///
/// 只删已知后缀，不做通配删除——避免误伤同目录下的同名兄弟文件。
pub fn remove_store(db_path: &str) -> Result<Vec<PathBuf>, std::io::Error> {
    let base = Path::new(db_path);
    let dir = base.parent().unwrap_or_else(|| Path::new("."));
    let stem = base
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut removed = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(removed),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // 命中规则：完全同名，或「同名 + 已知后缀」
        let suffix = name
            .strip_prefix(&format!("{stem}."))
            .unwrap_or("");
        let is_ours = name == stem
            || (!suffix.is_empty()
                && (matches!(suffix, "gver" | "meta.json" | "flush_ok" | "lock")
                    || suffix == "vec"
                    || suffix == "wal"
                    // payload 分片：`{stem}.pld.{序号}`
                    || suffix.starts_with("pld.")));
        if !is_ours {
            continue;
        }
        if entry.path().is_file() {
            std::fs::remove_file(entry.path())?;
            removed.push(entry.path());
        }
    }
    removed.sort();
    Ok(removed)
}

/// 最小 SHA-256 实现（避免为一次哈希引入依赖）
///
/// 只用于指纹，不涉及安全边界——但仍是完整实现，不是玩具哈希。
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    h.iter().map(|v| format!("{v:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vectors() {
        // 空串与 "abc" 是 FIPS 180-2 的标准测试向量
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn fingerprint_changes_with_every_parameter() {
        let base = fingerprint_of("m", 512, true);
        assert_ne!(base, fingerprint_of("m2", 512, true), "换模型必须换指纹");
        assert_ne!(base, fingerprint_of("m", 1024, true), "换维度必须换指纹");
        assert_ne!(
            base,
            fingerprint_of("m", 512, false),
            "归一化方式变了就是另一个空间"
        );
        assert_eq!(base, fingerprint_of("m", 512, true), "同参数必须稳定");
    }

    #[test]
    fn same_dim_different_model_is_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("x.tdb").to_string_lossy().into_owned();

        let stored = StoreMeta::new("pizza-embed-zh-small", 512, true);
        write_meta(&db, &stored).unwrap();

        // 维度相同、模型不同：这正是 TriviumDB 拦不住的那一类
        let current = StoreMeta::new("bge-small-zh-v1.5", 512, true);
        assert_eq!(current.dim, stored.dim);
        assert!(matches!(
            check_meta(&db, &current, true).unwrap(),
            MetaCheck::Mismatch { .. }
        ));

        // 完全一致才算 Match
        assert_eq!(check_meta(&db, &stored, true).unwrap(), MetaCheck::Match);
    }

    #[test]
    fn empty_store_without_meta_can_be_created() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("y.tdb").to_string_lossy().into_owned();
        let expected = StoreMeta::new("m", 512, true);
        assert_eq!(check_meta(&db, &expected, false).unwrap(), MetaCheck::Missing);
    }

    #[test]
    fn populated_store_without_meta_requires_adoption() {
        // 这是 B 方案的核心：有数据但没 meta，来源不明，不能静默接管
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("z.tdb").to_string_lossy().into_owned();
        let expected = StoreMeta::new("m", 512, true);
        assert_eq!(
            check_meta(&db, &expected, true).unwrap(),
            MetaCheck::MissingButNotEmpty
        );
    }

    #[test]
    fn meta_path_handles_trailing_slash_and_windows_sep() {
        assert_eq!(meta_path("/data/dayu.tdb"), PathBuf::from("/data/dayu.tdb.meta.json"));
        assert_eq!(meta_path("/data/dayu.tdb/"), PathBuf::from("/data/dayu.tdb.meta.json"));
        assert_eq!(
            meta_path(r"C:\data\dayu.tdb"),
            PathBuf::from(r"C:\data\dayu.tdb.meta.json")
        );
        assert_eq!(meta_path("dayu"), PathBuf::from("dayu.meta.json"));
    }

    #[test]
    fn remove_store_deletes_all_companion_files_but_not_neighbours() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("dayu.tdb").to_string_lossy().into_owned();
        let files = [
            "dayu.tdb",
            "dayu.tdb.vec",
            "dayu.tdb.wal",
            "dayu.tdb.pld.706",
            "dayu.tdb.gver",
            "dayu.tdb.meta.json",
            "dayu.tdb.lock",
            "dayu.tdb.flush_ok",
            "dayu.tdb.bak",       // 用户自己备份的，不能删
            "dayu.tdb2",          // 另一个库，不能删
            "other.tdb",          // 另一个库，不能删
        ];
        for f in files {
            std::fs::write(dir.path().join(f), b"x").unwrap();
        }

        let removed = remove_store(&db).unwrap();
        let names: Vec<String> = removed
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();

        assert_eq!(
            names,
            vec![
                "dayu.tdb",
                "dayu.tdb.flush_ok",
                "dayu.tdb.gver",
                "dayu.tdb.lock",
                "dayu.tdb.meta.json",
                "dayu.tdb.pld.706",
                "dayu.tdb.vec",
                "dayu.tdb.wal",
            ]
        );
        assert!(dir.path().join("dayu.tdb.bak").exists(), "备份文件必须保留");
        assert!(dir.path().join("dayu.tdb2").exists());
        assert!(dir.path().join("other.tdb").exists());
    }
}
