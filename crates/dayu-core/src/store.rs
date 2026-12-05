//! 打开库的统一入口：维度探测 + 模型指纹校验
//!
//! 所有需要打开 `TriviumStorage` 的地方都应该走这里，而不是各自调
//! `TriviumStorage::with_dim`——否则会漏掉指纹校验（`docs/02` 条目 6.8）。
//!
//! 分工：
//! - `dayu-storage::meta` 负责「元数据长什么样、怎么算指纹」
//! - `TriviumStorage::open_checked` 负责「不符就拒绝」
//! - 这里负责「从配置拼出期望的元数据、决定要不要校验」

use dayu_domain::error::CoreError;
use dayu_domain::traits::EmbeddingBackend;
use dayu_domain::types::Config;
use dayu_storage::TriviumStorage;
use std::path::Path;
use dayu_storage::meta::StoreMeta;

/// 从配置与后端维度构造期望的元数据
///
/// `embedding_model_id` 为空时返回 `None`：不启用指纹校验。
/// 这是给测试与「纯向量库」场景留的出口，生产配置必须填。
pub fn expected_meta(config: &Config, dim: usize) -> Option<StoreMeta> {
    let model_id = config.embedding_model_id.trim();
    if model_id.is_empty() {
        return None;
    }
    Some(StoreMeta::new(model_id, dim, config.embedding_normalized))
}

/// 打开库并校验指纹
///
/// 维度取后端实际输出，而不是 `config.embedding_dim`——后者是「期望值」，
/// 只在 `Some(n)` 时用于锁模型，不该作为打开库的依据。
pub fn open_store(path: &str, config: &Config, backend: &dyn EmbeddingBackend) -> Result<TriviumStorage, CoreError> {
    let dim = backend.dimension();
    if dim == 0 {
        return Err(CoreError::Config("[STORE] 嵌入后端报告维度为 0，无法打开库".into()));
    }
    // TriviumDB 只建库文件，不建父目录。发布形态默认库在 `<安装根>/out/`，
    // 而 `out/` 是运行时产物目录，解压后不存在。不先建目录，首次启动会报
    // 「系统找不到指定的路径（os error 3）」。
    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            CoreError::Config(format!(
                "[STORE] 无法创建库目录 {}：{e}",
                parent.display()
            ))
        })?;
    }
    let meta = expected_meta(config, dim);
    let store = TriviumStorage::open_checked(path, dim, meta.as_ref()).map_err(|e| {
        CoreError::Config(format!(
            "[STORE] 打开失败 {path}（{dim} 维，模型 {}）：{e}",
            meta.as_ref()
                .map(|m| m.model_id.as_str())
                .unwrap_or("<未配置>")
        ))
    })?;
    // TriviumDB 的 `flush()` 无条件全量重写全部文件（555 MB 库 3-5 秒）。
    // 记忆本体走 WAL，索引是派生物，按配置降频。详见
    // `Config::storage_flush_every_n` 的注释。
    store.set_flush_every_n(config.storage_flush_every_n);
    Ok(store)
}

/// 只探测维度，不校验指纹（迁移工具用）
pub fn probe(path: &str) -> Result<Option<usize>, CoreError> {
    TriviumStorage::probe_dimension(path).map_err(|e| CoreError::Config(format!("[STORE] 探测维度失败 {path}：{e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_embedding::TestEmbeddingBackend;

    fn backend(dim: usize) -> TestEmbeddingBackend {
        TestEmbeddingBackend::new(dim)
    }

    /// `TriviumStorage` 没实现 `Debug`，`unwrap_err` 用不了
    fn expect_err<T>(r: Result<T, CoreError>) -> CoreError {
        match r {
            Ok(_) => panic!("期望返回错误，实际成功"),
            Err(e) => e,
        }
    }

    #[test]
    fn empty_model_id_disables_fingerprint() {
        let config = Config::default();
        assert!(
            config
                .embedding_model_id
                .is_empty()
        );
        assert!(expected_meta(&config, 512).is_none());
    }

    #[test]
    fn configured_model_id_produces_meta() {
        let config = Config {
            embedding_model_id: "infinilabs/pizza-embed-zh-small-v1".into(),
            ..Config::default()
        };
        let meta = expected_meta(&config, 512).unwrap();
        assert_eq!(meta.dim, 512);
        assert!(meta.normalized);
        assert_eq!(meta.fingerprint, "infinilabs/pizza-embed-zh-small-v1|512|true");
    }

    #[test]
    fn open_store_rejects_zero_dim_backend() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("z.tdb")
            .to_string_lossy()
            .into_owned();
        let err = expect_err(open_store(&path, &Config::default(), &backend(0)));
        assert!(format!("{err}").contains("维度为 0"));
    }

    #[test]
    fn open_store_writes_meta_for_new_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("n.tdb")
            .to_string_lossy()
            .into_owned();
        let config = Config {
            embedding_model_id: "test-model".into(),
            ..Config::default()
        };

        let store = open_store(&path, &config, &backend(16)).unwrap();
        assert_eq!(store.dimension(), 16);

        let meta = dayu_storage::meta::read_meta(&path)
            .unwrap()
            .unwrap();
        assert_eq!(meta.model_id, "test-model");
        assert_eq!(meta.dim, 16);
    }

    #[test]
    fn open_store_rejects_model_switch_on_same_dim() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("s.tdb")
            .to_string_lossy()
            .into_owned();

        let pizza = Config {
            embedding_model_id: "pizza-512".into(),
            ..Config::default()
        };
        let store = open_store(&path, &pizza, &backend(16)).unwrap();
        drop(store);

        // 同维度、不同模型：必须拒绝
        let bge = Config {
            embedding_model_id: "bge-512".into(),
            ..Config::default()
        };
        let err = expect_err(open_store(&path, &bge, &backend(16)));
        let msg = format!("{err}");
        assert!(msg.contains("嵌入模型不匹配"), "实际：{msg}");
        assert!(msg.contains("reembed"));
    }
}
