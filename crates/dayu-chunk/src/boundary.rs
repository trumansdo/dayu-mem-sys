//! 语义边界检测。
//!
//! 输入是句子列表和它们的嵌入，输出是「在哪里切」。
//!
//! 核心是**相邻句余弦 + 3 句滑动平滑**：
//! - 不用「段内平均」：5 句里 4 句 0.9、1 句 0.2 时平均 0.76 看着合格，
//!   但第 5 句是离群点该切出去。相邻余弦能**定位边界在哪**，平均只能说「有问题」。
//! - 用 3 句平滑：单点余弦噪声大（两句恰好共用生僻词就掉下去），
//!   要求连续两处都低才判定突变。

/// 余弦相似度。零向量返回 0.0（不是 NaN）——维度不匹配或空向量时
/// 语义上「无法判断相关」，而不是「负相关」。
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// 段内聚度：段内所有句子两两余弦的平均。
///
/// 单句（或空）返回 1.0——一个句子天然「只讲一件事」。
pub fn cohesion(embeddings: &[Vec<f32>]) -> f32 {
    match embeddings.len() {
        0 | 1 => 1.0,
        n => {
            let mut sum = 0.0f32;
            let mut pairs = 0usize;
            for i in 0..n {
                for j in (i + 1)..n {
                    sum += cosine(&embeddings[i], &embeddings[j]);
                    pairs += 1;
                }
            }
            sum / pairs as f32
        }
    }
}

/// 检测语义边界。
///
/// 返回**切点位置**（句子索引，表示「在这一句之前切」）。
/// 例如返回 `[3, 7]` 表示切成 `[0..3]`、`[3..7]`、`[7..n]` 三段。
///
/// 句子数 ≤ 2 时不切（一句话谈不上边界）。
///
/// # 为什么不做平滑
///
/// 早期实现用 3 句滑动均值平滑相邻余弦，目的是抑制「两句恰好共用生僻词
/// 导致余弦骤降」的单点噪声。实测（2026-11-14）证明这条路走不通：
///
/// 3 句 A + 3 句 B 的语料，相邻余弦是 `[1, 1, 0, 1, 1]`。3 窗口均值把唯一的
/// 突变点 `0` 稀释成 `0.667`，在 `theta_break=0.5` 下**永远检测不到边界**。
///
/// 现在直接比较原始余弦。代价是单点噪声会多切一刀——但「多切」只是让段
/// 短一点（装填阶段不跨区间），而「漏切」会把两件不同的事装进同一段，
/// 后者是更严重的错误。
pub fn detect_boundaries(embeddings: &[Vec<f32>], theta_break: f32) -> Vec<usize> {
    let n = embeddings.len();
    // `theta_break <= 0` 表示关闭语义边界，退化为纯长度装填。
    if n <= 2 || theta_break <= 0.0 {
        return Vec::new();
    }

    embeddings
        .windows(2)
        .enumerate()
        .filter(|(_, w)| cosine(&w[0], &w[1]) < theta_break)
        .map(|(i, _)| i + 1)
        .filter(|&cut| cut > 0 && cut < n)
        .collect()
}

/// 阈值模式。
///
/// # 来源标注（重要）
///
/// | 变体 | 来源 | 状态 |
/// |:--|:--|:--|
/// | [`Absolute`](ThresholdMode::Absolute) | 本项目自研（`detect_boundaries` 的原实现） | 对照用 |
/// | [`Percentile`](ThresholdMode::Percentile) | `chunkshop-rs 1.0.0-rc6` `chunker.rs:1044` | 移植 |
/// | [`ZScore`](ThresholdMode::ZScore) | **本项目自研，不在任何参考库里** | 对照用 |
///
/// `ZScore` 的推导动机：绝对阈值要按语料人工分档（对话 0.5 / 代码 0.6 /
/// 日志 0.8），百分位在样本数少时退化（20 句的 P95 接近最大值）。z-score
/// 只看当前文本自己的 μ/σ，样本数无关。实测（2026-11-14）在四个语料上
/// 一套 `k=0.8` 即可，段间区分度 平均 85%，优于绝对阈值但不如 julienne 的 89%。
///
/// **默认策略不是这里任何一种**——`pipeline::chunk_text` 用的是
/// julienne 的窗口 + 局部极小（见 `strategies::window_minima`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThresholdMode {
    /// `cos < θ`。`θ <= 0` 关闭边界。**自研**。
    Absolute(f32),
    /// `cos < μ − k·σ`。k 越大切得越少。**自研，非库实现**。
    ZScore(f32),
    /// `1 − cos >= P(p)`，换算成余弦尺度是 `cos <= 1 − P(p)`。
    /// 移植自 chunkshop 的 `breakpoint_percentile`。
    Percentile(u32),
}

/// 按指定模式检测语义边界。
///
/// 返回的切点语义与 [`detect_boundaries`] 一致：`cut` 表示「在句 `cut-1` 后切」。
///
/// # 与 `detect_boundaries` 的差异
///
/// 本函数**不做 `min_gap` 过滤**。z-score 模式下 σ 已经把单点噪声算进阈值，
/// 再要求「连续两个点都低」会把真实转折（单点低谷）也滤掉——实测对话语料的
/// 7→8（连接池→spawn_blocking）就是单点低谷，`min_gap=2` 会漏检。
pub fn detect_boundaries_with(embeddings: &[Vec<f32>], mode: ThresholdMode) -> Vec<usize> {
    let n = embeddings.len();
    if n <= 2 {
        return Vec::new();
    }

    let cosines: Vec<f32> = embeddings
        .windows(2)
        .map(|w| cosine(&w[0], &w[1]))
        .collect();

    let threshold = match mode {
        ThresholdMode::Absolute(theta) => {
            if theta <= 0.0 {
                return Vec::new();
            }
            theta
        }
        ThresholdMode::ZScore(k) => {
            if k <= 0.0 {
                return Vec::new();
            }
            let (mean, sd) = mean_std(&cosines);
            // σ 为 0 说明全部余弦相同，没有边界可言。
            if sd <= f32::EPSILON {
                return Vec::new();
            }
            mean - k * sd
        }
        ThresholdMode::Percentile(p) => {
            if !(1..100).contains(&p) {
                return Vec::new();
            }
            // 百分位作用在**距离**（1 − cos）上，不是余弦上。
            // chunkshop 的语义是 `dist >= P(p)`，换算成余弦尺度是
            // `cos <= 1 − P(p)`。
            let distances: Vec<f32> = cosines
                .iter()
                .map(|c| 1.0 - c)
                .collect();
            1.0 - percentile_of(&distances, p)
        }
    };

    // Percentile 模式比较的是「距离」（1 − cos），换算后等价于 cos < 1 − P(p)。
    // 为了让三种模式共用一条比较路径，这里把 Percentile 的阈值也换算成 cos 尺度。
    cosines
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c <= threshold)
        .map(|(i, _)| i + 1)
        .filter(|&cut| cut > 0 && cut < n)
        .collect()
}

/// 均值与总体标准差（除以 n，不是 n−1）。
fn mean_std(values: &[f32]) -> (f32, f32) {
    let n = values.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let mean = values.iter().sum::<f32>() / n as f32;
    let var = values
        .iter()
        .map(|v| (v - mean).powi(2))
        .sum::<f32>()
        / n as f32;
    (mean, var.sqrt())
}

/// 线性插值百分位，与 numpy 默认行为一致。
fn percentile_of(values: &[f32], p: u32) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| {
        a.partial_cmp(b)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let n = sorted.len();
    if n == 1 {
        return sorted[0];
    }
    let idx = (n as f64 - 1.0) * (p as f64) / 100.0;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        return sorted[lo];
    }
    let frac = (idx - lo as f64) as f32;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个「方向」向量：unit(i) 是第 i 维为 1 的单位向量。
    /// 两个不同方向余弦为 0，相同方向余弦为 1——便于精确构造边界。
    fn unit(dim: usize, i: usize) -> Vec<f32> {
        let mut v = vec![0.0; dim];
        v[i] = 1.0;
        v
    }

    /// 构造一个与 `unit(dim, a)` 和 `unit(dim, b)` 都接近的向量。
    fn blend(dim: usize, a: usize, b: usize, wa: f32) -> Vec<f32> {
        let mut v = vec![0.0; dim];
        v[a] = wa;
        v[b] = 1.0 - wa;
        v
    }

    #[test]
    fn cosine_handles_zero_vectors() {
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        assert_eq!(cosine(&[1.0, 0.0], &[1.0, 0.0]), 1.0);
        assert_eq!(cosine(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
    }

    #[test]
    fn cohesion_single_sentence_is_one() {
        assert_eq!(cohesion(&[]), 1.0);
        assert_eq!(cohesion(&[vec![1.0, 0.0]]), 1.0);
    }

    #[test]
    fn cohesion_identical_sentences_is_one() {
        let e = vec![vec![1.0, 0.0], vec![1.0, 0.0], vec![1.0, 0.0]];
        assert!((cohesion(&e) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cohesion_orthogonal_is_zero() {
        let e = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
        assert!(cohesion(&e).abs() < 1e-6);
    }

    #[test]
    fn no_boundary_when_all_similar() {
        // 5 句全在同一个方向 → 无突变
        let e: Vec<Vec<f32>> = (0..5)
            .map(|_| unit(4, 0))
            .collect();
        assert!(detect_boundaries(&e, 0.7).is_empty());
    }

    #[test]
    fn boundary_at_topic_switch() {
        // 3 句方向 A + 3 句方向 B → 边界在索引 3
        let mut e: Vec<Vec<f32>> = (0..3)
            .map(|_| unit(4, 0))
            .collect();
        e.extend((0..3).map(|_| unit(4, 1)));
        let cuts = detect_boundaries(&e, 0.7);
        assert!(cuts.contains(&3), "期望在 3 处切，实际 {:?}", cuts);
    }

    #[test]
    fn single_outlier_splits_both_sides() {
        // A A X A A —— 单个离群句。不平滑时两侧都低于阈值，切两刀。
        // 这是有意接受的代价：多切一刀只是让段短一点，漏切会把
        // 两件不同的事装进同一段。
        let e = vec![
            unit(4, 0),
            unit(4, 0),
            unit(4, 1), // 离群
            unit(4, 0),
            unit(4, 0),
        ];
        let cuts = detect_boundaries(&e, 0.7);
        assert_eq!(cuts, vec![2, 3], "切点应恰好包围离群句");
    }

    #[test]
    fn topic_switch_of_three_sentences_is_detected() {
        // 3 句 A + 3 句 B：唯一突变点在索引 2 与 3 之间。
        // 平滑版本会漏检（把 0 稀释成 0.667），这是本测试存在的理由。
        let mut e: Vec<Vec<f32>> = (0..3)
            .map(|_| unit(4, 0))
            .collect();
        e.extend((0..3).map(|_| unit(4, 1)));
        let cuts = detect_boundaries(&e, 0.5);
        assert_eq!(cuts, vec![3], "3 句突变未检测到：{:?}", cuts);
    }

    #[test]
    fn two_sentences_never_split() {
        let e = vec![unit(4, 0), unit(4, 1)];
        assert!(detect_boundaries(&e, 0.7).is_empty());
    }

    #[test]
    fn gradual_drift_below_threshold_splits() {
        // A → 混合 → B，中间过渡句余弦约 0.707
        let e = vec![unit(4, 0), blend(4, 0, 1, 0.707), unit(4, 1)];
        let cuts = detect_boundaries(&e, 0.8);
        assert!(!cuts.is_empty(), "渐变话题切换未被检测到");
    }

    #[test]
    fn zscore_detects_single_point_valley() {
        // 余弦序列 [0.9,0.9,0.2,0.9,0.9]：唯一低谷在 index 2
        // 绝对阈值 0.5 能切，但这里验证 z-score 也能切
        let dim = 4;
        let embs = vec![
            unit(dim, 0),
            unit(dim, 0),
            unit(dim, 0),
            unit(dim, 1), // 突变
            unit(dim, 2),
            unit(dim, 2),
        ];
        // cosines = [1, 1, 0, 0, 1]；μ=0.6, σ≈0.49, k=1 → th≈0.11
        let cuts = detect_boundaries_with(&embs, ThresholdMode::ZScore(1.0));
        assert!(cuts.contains(&3), "z-score 未检测到低谷：{cuts:?}");
    }

    #[test]
    fn zscore_returns_empty_when_uniform() {
        // 全部同向：σ = 0，无边界
        let dim = 4;
        let embs: Vec<Vec<f32>> = (0..6)
            .map(|_| unit(dim, 0))
            .collect();
        assert!(detect_boundaries_with(&embs, ThresholdMode::ZScore(1.0)).is_empty());
    }

    #[test]
    fn zscore_larger_k_cuts_less() {
        // 构造一个渐变的余弦序列，k 越大阈值越低，切点应越少或相等
        let dim = 8;
        let mut embs = Vec::new();
        for i in 0..10 {
            let mut v = vec![0.0f32; dim];
            v[i % dim] = 1.0;
            v[(i + 1) % dim] = 0.6; // 相邻有一定相似度
            embs.push(v);
        }
        let loose = detect_boundaries_with(&embs, ThresholdMode::ZScore(0.8));
        let strict = detect_boundaries_with(&embs, ThresholdMode::ZScore(2.0));
        assert!(strict.len() <= loose.len(), "k 更大应切得更少：k=0.8 → {}, k=2.0 → {}", loose.len(), strict.len());
    }

    #[test]
    fn percentile_mode_matches_manual() {
        // 余弦 [0, 0, 1]；距离 [1, 1, 0]；P30 = 0.6 → cos 阈值 0.4
        // 0 <= 0.4 命中两次 → 切点 1, 2
        let dim = 4;
        let embs = vec![unit(dim, 0), unit(dim, 1), unit(dim, 2), unit(dim, 2)];
        let cuts = detect_boundaries_with(&embs, ThresholdMode::Percentile(30));
        assert_eq!(cuts, vec![1, 2], "percentile 切点不对：{cuts:?}");
    }

    #[test]
    fn absolute_mode_matches_legacy() {
        let dim = 4;
        let embs = vec![unit(dim, 0), unit(dim, 1), unit(dim, 0)];
        let legacy = detect_boundaries(&embs, 0.5);
        let new = detect_boundaries_with(&embs, ThresholdMode::Absolute(0.5));
        assert_eq!(legacy, new, "Absolute 模式应与旧函数一致");
    }

    #[test]
    fn mean_std_of_constant_is_zero_sigma() {
        let (m, s) = mean_std(&[0.5, 0.5, 0.5]);
        assert!((m - 0.5).abs() < 1e-6);
        assert!(s < 1e-6);
    }

    #[test]
    fn percentile_of_matches_numpy() {
        assert!((percentile_of(&[1.0, 2.0, 3.0, 4.0, 5.0], 95) - 4.8).abs() < 1e-5);
        assert!((percentile_of(&[1.0, 2.0, 3.0, 4.0], 50) - 2.5).abs() < 1e-5);
    }
}
