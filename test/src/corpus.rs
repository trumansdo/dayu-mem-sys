//! 图构造规则：把数据集变成「球 + 管道」的拓扑
//!
//! 基准测试的球不是随便堆的——它们的拓扑结构决定召回效果。这套规则必须在
//! Rust 与 cjs 两侧完全一致，否则 `bench-scale` 的数字与历史不可比。
//!
//! 两条规则：
//!
//! 1. **域内连边**：同 domain 的记忆按 `(j + k*7) % m` 连两条边（k=1,2），
//!    权重 `0.5 + ((j+k) % 5) * 0.1` 落在 0.5–0.9。乘 7 是为了让连接
//!    在组内均匀铺开而不形成局部小团。
//! 2. **跨域骨架**：每 40 条取一条连到 `i+137`，权重 0.05–0.15。这些是
//!    弱边，只保证图连通，不参与扩散主路径。
//!
//! 两个常数（7、40/137）都是经验值，改动会让历史数字失效。

use crate::corpus_data;
use crate::dataset::Memory;

/// 边集合。用平行数组而非 `Vec<(usize, usize, f32)>` 是为了批量建边时
/// 少一次解构，10 万球规模下差几百毫秒。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Edges {
    pub a: Vec<usize>,
    pub b: Vec<usize>,
    pub w: Vec<f32>,
}

impl Edges {
    pub fn len(&self) -> usize {
        self.a.len()
    }

    pub fn is_empty(&self) -> bool {
        self.a.is_empty()
    }
}

/// 按 domain 分组连边 + 跨域骨架
pub fn build_edges(mems: &[Memory]) -> Edges {
    let mut e = Edges::default();
    if mems.is_empty() {
        return e;
    }

    // ---------- 1. 域内 ----------
    let mut by_domain: std::collections::HashMap<&str, Vec<usize>> =
        std::collections::HashMap::new();
    for (i, m) in mems.iter().enumerate() {
        by_domain.entry(m.domain.as_str()).or_default().push(i);
    }

    for members in by_domain.values() {
        let n = members.len();
        if n < 2 {
            continue;
        }
        for j in 0..n {
            for k in 1..=2usize {
                let x = members[j];
                let y = members[(j + k * 7) % n];
                if x == y {
                    continue;
                }
                e.a.push(x);
                e.b.push(y);
                e.w.push(0.5 + ((j + k) % 5) as f32 * 0.1);
            }
        }
    }

    // ---------- 2. 跨域骨架 ----------
    let n = mems.len();
    let mut i = 0;
    while i < n {
        let x = i;
        let y = (i + 137) % n;
        if x != y {
            e.a.push(x);
            e.b.push(y);
            e.w.push(0.05 + (i % 3) as f32 * 0.05);
        }
        i += 40;
    }

    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mems(domains: &[&str]) -> Vec<Memory> {
        domains
            .iter()
            .enumerate()
            .map(|(i, d)| Memory {
                text: format!("m{i}"),
                domain: d.to_string(),
            })
            .collect()
    }

    #[test]
    fn empty_input_gives_empty_edges() {
        assert!(build_edges(&[]).is_empty());
    }

    #[test]
    fn single_domain_of_two_links_both_ways() {
        let e = build_edges(&mems(&["a", "a"]));
        // n=2：j=0 时 k=1 → (0+7)%2=1 有效，k=2 → (0+14)%2=0 自环跳过；
        //       j=1 时 k=1 → (1+7)%2=0 有效，k=2 → (1+14)%2=1 自环跳过。
        // 所以域内 2 条（双向），再加骨架 i=0 的 1 条，共 3 条。
        assert_eq!(e.len(), 3);
        // 域内权重 0.5~0.9，骨架权重 0.05~0.15
        assert!(e.w.iter().any(|w| (0.5..=0.9).contains(w)));
        assert!(e.w.iter().any(|w| *w < 0.2));
    }

    #[test]
    fn singleton_domain_has_no_intra_edges() {
        let e = build_edges(&mems(&["a"]));
        // 只有跨域骨架，n=1 时 (0+137)%1=0 自环被跳过
        assert!(e.is_empty());
    }

    #[test]
    fn cross_domain_skeleton_every_40() {
        // 100 条同域：域内 200 条 + 骨架 ceil(100/40)=3 条（i=0,40,80）
        let e = build_edges(&mems(&vec!["a"; 100]));
        assert_eq!(e.len(), 200 + 3);
    }

    #[test]
    fn weights_are_in_expected_ranges() {
        let e = build_edges(&mems(&vec!["a"; 100]));
        for w in &e.w {
            assert!(
                (*w >= 0.05 - 1e-6 && *w <= 0.15 + 1e-6) || (*w >= 0.5 - 1e-6 && *w <= 0.9 + 1e-6),
                "权重 {w} 不在预期区间"
            );
        }
    }
}

// ---------- 语料展开 ----------

/// 把 375 条基础句铺成 `n` 条记忆
///
/// 超出基础句数量后，每条重复句前面加一个口语化前缀（`LEADINS` 循环）。
/// 这样 10 万条记忆里没有两条逐字相同，但语义分布与基础句一致——
/// 去重基准要的就是「同义不同字」的输入。
///
/// 与 cjs 版逐字对齐：`r = i - BASE`，`lead = LEADINS[(1 + r/BASE) % LEADINS.len()]`。
pub fn expand(n: usize) -> Vec<Memory> {
    let base = base_memories();
    let mut out = Vec::with_capacity(n);
    let mut i = 0usize;
    while out.len() < n {
        if i < base.len() {
            out.push(base[i].clone());
        } else {
            let r = i - base.len();
            let b = &base[r % base.len()];
            let lead = corpus_data::LEADINS[(1 + r / base.len()) % corpus_data::LEADINS.len()];
            out.push(Memory {
                text: format!("{lead}{}", b.text),
                domain: b.domain.clone(),
            });
        }
        i += 1;
    }
    out
}

/// 基础句：15 域 × 25 条
fn base_memories() -> Vec<Memory> {
    let mut v = Vec::with_capacity(corpus_data::DOMAINS.len() * 25);
    for (di, sentences) in corpus_data::CORPUS.iter().enumerate() {
        for s in *sentences {
            v.push(Memory {
                text: (*s).to_string(),
                domain: corpus_data::DOMAINS[di].to_string(),
            });
        }
    }
    v
}

/// 查询集：`(文本, 期望领域)`
pub fn queries() -> Vec<(String, String)> {
    corpus_data::QUERIES
        .iter()
        .map(|(q, d)| ((*q).to_string(), (*d).to_string()))
        .collect()
}

/// 数据集来源指纹：语料 + 展开规则 + 生成器三份源文件的 sha1
///
/// 只纳入文件名与内容，不纳入绝对路径——把仓库换个位置不该让全部向量缓存失效。
///
/// Rust 化后这三个文件变了（`.cjs` → `.rs`），所以 `sourceHash` 与历史不同，
/// 旧向量缓存会自动失效。这是正确的：语料确实换了宿主。
pub fn source_hash() -> String {
    use sha1::{Digest, Sha1};
    let files = [
        ("corpus_data.rs", include_bytes!("corpus_data.rs").as_slice()),
        ("corpus.rs", include_bytes!("corpus.rs").as_slice()),
        ("gen_dataset.rs", include_bytes!("tools/gen_dataset.rs").as_slice()),
    ];
    let mut h = Sha1::new();
    for (name, bytes) in files {
        h.update(name.as_bytes());
        h.update([0u8]);
        h.update(bytes);
        h.update([0u8]);
    }
    format!("{:x}", h.finalize())
}
