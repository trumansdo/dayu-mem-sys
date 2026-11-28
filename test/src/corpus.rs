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
        // n=2：j=0 连 (0+7)%2=1，j=1 连 (1+7)%2=0，两条 k 各一次共 4 条
        assert_eq!(e.len(), 4);
        assert!(e.w.iter().all(|w| (0.5..=0.9).contains(w)));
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
