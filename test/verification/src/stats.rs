//! 统计小工具
//!
//! 基准测试要的统计量很少，但每个都有个坑：
//!
//! - `mean` 在空切片上返回 `None` 而不是 `0.0`——把「没数据」当成「平均值 0」
//!   会让一张全空的表看起来像「延迟极低」。
//! - `percentile` 用**线性插值**而非取最近秩：小样本（n=3）时最近秩会让
//!   p95 直接等于最大值，掩盖分布。
//! - `rate` 的分母为 0 时返回 `None`，同理。

/// 算术平均。空输入返回 `None`。
pub fn mean(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    Some(xs.iter().sum::<f64>() / xs.len() as f64)
}

/// 分位数（0.0–1.0），线性插值。空输入返回 `None`。
///
/// 会排序输入的副本，不修改原切片。
pub fn percentile(xs: &[f64], p: f64) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut v: Vec<f64> = xs.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pos = p.clamp(0.0, 1.0) * (v.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        return Some(v[lo]);
    }
    let w = pos - lo as f64;
    Some(v[lo] * (1.0 - w) + v[hi] * w)
}

/// 命中率：`hit / total`。分母为 0 返回 `None`。
pub fn rate(hit: usize, total: usize) -> Option<f64> {
    if total == 0 {
        return None;
    }
    Some(hit as f64 / total as f64)
}

/// 余弦相似度。
///
/// 任一向量为零时返回 `None`：零向量的方向未定义，把它当成 0.0 会让
/// 「嵌入失败」伪装成「语义无关」，而两者该走完全不同的处理路径。
pub fn cos(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as f64, *y as f64);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return None;
    }
    Some(dot / (na.sqrt() * nb.sqrt()))
}

/// 一次性算出基准表常用的几个量
#[derive(Debug, Clone, serde::Serialize)]
pub struct Summary {
    pub n: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub min: f64,
    pub max: f64,
}

impl Summary {
    pub fn of(xs: &[f64]) -> Option<Self> {
        if xs.is_empty() {
            return None;
        }
        Some(Self {
            n: xs.len(),
            mean: mean(xs)?,
            p50: percentile(xs, 0.5)?,
            p95: percentile(xs, 0.95)?,
            min: xs.iter().copied().fold(f64::INFINITY, f64::min),
            max: xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_returns_none() {
        assert!(mean(&[]).is_none());
        assert!(percentile(&[], 0.5).is_none());
        assert!(rate(0, 0).is_none());
    }

    #[test]
    fn percentile_interpolates() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(percentile(&v, 0.5), Some(3.0));
        // p95 在 5 个点上插值到 4.8，不是直接给 5.0
        assert!((percentile(&v, 0.95).unwrap() - 4.8).abs() < 1e-9);
    }

    #[test]
    fn percentile_does_not_mutate() {
        let v = [3.0, 1.0, 2.0];
        let _ = percentile(&v, 0.5);
        assert_eq!(v, [3.0, 1.0, 2.0]);
    }

    #[test]
    fn summary_of_single() {
        let s = Summary::of(&[7.0]).unwrap();
        assert_eq!(s.n, 1);
        assert_eq!(s.mean, 7.0);
        assert_eq!(s.p95, 7.0);
    }

    #[test]
    fn cos_basics() {
        assert!((cos(&[1.0, 0.0], &[1.0, 0.0]).unwrap() - 1.0).abs() < 1e-9);
        assert!((cos(&[1.0, 0.0], &[0.0, 1.0]).unwrap() - 0.0).abs() < 1e-9);
        assert!((cos(&[1.0, 0.0], &[-1.0, 0.0]).unwrap() + 1.0).abs() < 1e-9);
    }

    #[test]
    fn cos_rejects_zero_and_mismatch() {
        assert!(cos(&[0.0, 0.0], &[1.0, 1.0]).is_none());
        assert!(cos(&[1.0], &[1.0, 2.0]).is_none());
        assert!(cos(&[], &[]).is_none());
    }
}
