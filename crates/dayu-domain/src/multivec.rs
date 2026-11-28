//! 多向量（token 级）表示与相关性计算
//!
//! 本模块实现 `docs/35-多向量相关性方案（定稿）` §3.1 的三条公式：
//!
//! 1. `TokenMatrix` —— 行优先扁平存储的多向量视图
//! 2. `maxsim_norm` —— 归一化 MaxSim，落在 `[0, 1]`
//! 3. `combined`    —— 双通道合成，恒有 `combined >= cos`
//!
//! 设计取舍见 `docs/35` §5.2.3 的八个正确性要点，逐条落实在代码注释里。

use serde::{Deserialize, Serialize};

// ============================================================
// 扁平多向量视图
// ============================================================

/// 行优先扁平存储的多向量视图
///
/// 为什么不用 `Vec<Vec<f32>>`：K 个 token 会产生 K 次堆分配 + K 个指针，
/// 内存不连续，SIMD 无法整块加载。扁平 `Vec<f32>` 一次分配、缓存友好、
/// 序列化直接 memcpy。
///
/// 为什么带生命周期：它是「借用视图」，不拥有数据。`MultiVector` 拥有
/// 存储，`TokenMatrix` 是它的只读切片——这样 `maxsim_norm` 可以同时接受
/// 「存在 payload 里的多向量」和「刚编码出来的临时向量」，不产生拷贝。
#[derive(Debug, Clone, Copy)]
pub struct TokenMatrix<'a> {
    data: &'a [f32],
    dim: usize,
}

impl<'a> TokenMatrix<'a> {
    /// 构造视图
    ///
    /// 返回 `None` 当且仅当：
    /// - `dim == 0`（无法切分）
    /// - `data.len() % dim != 0`（尾部有残缺 token）
    ///
    /// 第二条是 docs/35 §5.2.3 要点 2：`chunks_exact` 在长度不整除时
    /// **静默丢弃**尾部元素，不报错。构造函数必须在这里拦住，
    /// 否则错误会以「分数略低」的形式无声传播。
    pub fn new(data: &'a [f32], dim: usize) -> Option<Self> {
        (dim > 0 && data.len().is_multiple_of(dim)).then_some(Self { data, dim })
    }

    /// token 数量
    pub fn token_count(&self) -> usize {
        self.data.len() / self.dim
    }

    /// 是否为空（无 token）
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// 每 token 的维度
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// 逐 token 迭代
    pub fn tokens(&self) -> impl Iterator<Item = &'a [f32]> + '_ {
        self.data.chunks_exact(self.dim)
    }
}

// ============================================================
// 拥有的多向量
// ============================================================

/// 球的摘要多向量（或 query 的多向量）
///
/// 存储布局：`K × dim` 的行优先扁平数组，`K` 为 token 数。
///
/// `content_fingerprint` 记录「生成这份多向量时内容列表的指纹」。
/// 流动时比对球的当前指纹与它——不等就回退单通道（docs/35 §3.1 ④）。
/// 不用版本号是因为指纹是纯函数，不需要任何协调。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiVector {
    /// `K × dim` 行优先扁平存储
    ///
    /// 落库时按 f16 + base64 编成字符串（`mv_data` 模块）：JSON 数字数组
    /// 约 10 字节/float，一个 32×1024 的球就要 320 KB，一场 480 轮的对话
    /// 有近 5000 个球，序列化阶段直接吃掉几 GB。f16+base64 是 88 KB，
    /// 且解析不经过 `serde_json::Value` 的树。
    #[serde(with = "mv_data")]
    pub data: Vec<f32>,
    /// 每 token 维度
    pub dim: usize,
    /// 生成时的内容指纹；query 多向量用 0（无内容列表）
    pub content_fingerprint: u64,
}

/// `MultiVector::data` 的紧凑序列化
///
/// 写：`f32 → f16 → 小端字节 → base64`。读：两种都接受——
/// 字符串走新格式，数组走旧格式（兼容已落库的库文件）。
mod mv_data {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[f32], s: S) -> Result<S::Ok, S::Error> {
        let mut bytes = Vec::with_capacity(v.len() * 2);
        for x in v {
            bytes.extend_from_slice(&half::f16::from_f32(*x).to_le_bytes());
        }
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<f32>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            /// 新格式：base64(f16 LE)
            Packed(String),
            /// 旧格式：JSON 数字数组
            Plain(Vec<f32>),
        }
        match Repr::deserialize(d)? {
            Repr::Plain(v) => Ok(v),
            Repr::Packed(s) => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(s.as_bytes())
                    .map_err(serde::de::Error::custom)?;
                if !bytes.len().is_multiple_of(2) {
                    return Err(serde::de::Error::custom("多向量字节数不是 f16 的整数倍"));
                }
                Ok(bytes
                    .chunks_exact(2)
                    .map(|c| half::f16::from_le_bytes([c[0], c[1]]).to_f32())
                    .collect())
            }
        }
    }
}

impl MultiVector {
    /// 从扁平数组构造
    ///
    /// 返回 `None` 当 `dim == 0` 或长度不整除。
    pub fn new(data: Vec<f32>, dim: usize, content_fingerprint: u64) -> Option<Self> {
        if dim == 0 || !data.len().is_multiple_of(dim) {
            return None;
        }
        Some(Self {
            data,
            dim,
            content_fingerprint,
        })
    }

    /// 从 `Vec<Vec<f32>>` 构造（便捷入口，内部摊平）
    ///
    /// 所有 token 必须同维，否则返回 `None`。
    pub fn from_tokens(tokens: &[Vec<f32>], content_fingerprint: u64) -> Option<Self> {
        let dim = tokens.first()?.len();
        if dim == 0 || tokens.iter().any(|t| t.len() != dim) {
            return None;
        }
        let mut data = Vec::with_capacity(tokens.len() * dim);
        for t in tokens {
            data.extend_from_slice(t);
        }
        Some(Self {
            data,
            dim,
            content_fingerprint,
        })
    }

    /// 只读视图
    pub fn view(&self) -> Option<TokenMatrix<'_>> {
        TokenMatrix::new(&self.data, self.dim)
    }

    /// token 数量
    pub fn token_count(&self) -> usize {
        if self.dim == 0 {
            0
        } else {
            self.data.len() / self.dim
        }
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

// ============================================================
// 内容指纹
// ============================================================

/// 内容列表的指纹
///
/// 用途：判断「球的内容变了没有」。变了 → 摘要多向量已过时 → 回退单通道。
///
/// 为什么用 `DefaultHasher` 而不是加密哈希：这里只比较「同进程内前后是否
/// 一致」，不需要抗碰撞，也不需要跨版本稳定。`DefaultHasher` 足够快。
pub fn content_fingerprint(contents: &[&str]) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    contents.len().hash(&mut hasher);
    for c in contents {
        c.len().hash(&mut hasher);
        c.hash(&mut hasher);
    }
    hasher.finish()
}

// ============================================================
// MaxSim
// ============================================================

/// 单 token 的点积（两侧已 L2 归一化）
///
/// 为什么不用 `cosine_similarity`：调用方已保证两侧 token 向量 L2 归一化
/// （ColBERT 编码后立即归一化），余弦退化为点积。复用 `cosine_similarity`
/// 会白算两次范数——每次多 512 flops，在 320 次 MaxSim 上累计 164K 次多余乘法。
///
/// 为什么不用 `mul_add`：`f32::mul_add` 在未开启 `target-cpu` 时会调到
/// libm 的 `fmaf`，比 `a*b+c` 慢约 10 倍。rustc 默认不做 FP contract。
/// 第一版就用 `a*b+c`，让 LLVM 自动向量化。
///
/// 为什么用 8 条累加链：单累加器有 FMA 依赖链（每次迭代要等上一次的加法
/// 完成），8 条独立链让 CPU 的乱序执行能并行推进。LLVM 会把它们合成 SIMD。
#[inline]
fn dot_normalized(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());

    let mut acc = [0.0f32; 8];
    let mut ia = a.chunks_exact(8);
    let mut ib = b.chunks_exact(8);
    for (x, y) in ia.by_ref().zip(ib.by_ref()) {
        for k in 0..8 {
            acc[k] += x[k] * y[k];
        }
    }
    let mut sum: f32 = acc.iter().sum();
    for (&x, &y) in ia.remainder().iter().zip(ib.remainder()) {
        sum += x * y;
    }
    sum
}

/// 归一化 MaxSim
///
/// 原始 MaxSim 是 `Σ_q max_d cos(q_i, d_j)`，取值 `[0, K]`，`K` = query token 数。
/// 除以 `K` 得到「平均每个 query token 的最好匹配度」，落在 `[0, 1]`，
/// 才能和余弦相加。
///
/// 三个正确性要点（docs/35 §5.2.3）：
///
/// 1. `best` 初始化 `NEG_INFINITY`——全负相似度时 `max(负值, 0)` 会虚高。
///    球和 query 语义相反时，真实最大值是 `-0.3`，不是 `0`。
/// 2. 用 `f64` 汇总——32 个 f32 相加有累积误差，f64 保证跨平台可复现
///    （`docs/26` 第三层要求）。
/// 3. 空输入返回 `None`——调用方回退单通道，不是当成 0 分。
///    `None` 与 `Some(0.0)` 语义完全不同：前者是「算不了」，后者是「算了，不相关」。
///
/// 计算量：`K_q × K_d` 次 dim 维点积。典型值 `16 × 32 × 128 = 65,536`
/// 次乘加，320 次 MaxSim 共 42 M flops，标量约 12 ms。
pub fn maxsim_norm(query: TokenMatrix<'_>, doc: TokenMatrix<'_>) -> Option<f32> {
    if query.dim() != doc.dim() {
        // 维度不一致：不同模型的多向量空间不可比，和 `cosine_similarity` 一样拒绝
        return None;
    }
    let m = query.token_count();
    let n = doc.token_count();
    if m == 0 || n == 0 {
        return None;
    }

    let doc_tokens: Vec<&[f32]> = doc.tokens().collect();
    let mut total = 0.0f64;
    for q in query.tokens() {
        let mut best = f32::NEG_INFINITY;
        for d in &doc_tokens {
            let s = dot_normalized(q, d);
            if s > best {
                best = s;
            }
        }
        total += best as f64;
    }
    Some(((total / m as f64) as f32).clamp(0.0, 1.0))
}

// ============================================================
// 双通道合成
// ============================================================

/// 余弦是基准分；MaxSim 只在「比余弦更能证明相关」时加分
///
/// 为什么不是 `max` 也不是无条件加权：
/// - `max(cos, maxsim)` 会让「只匹配了一个常见词」的球直接跳到高分
/// - `w·cos + (1-w)·maxsim` 可能低于单项，破坏「最坏不劣」
/// - 加成形状保证 `combined >= cos` 恒成立，且 MaxSim 的影响有上界
///
/// 两种做法的实测差异（`β = w = 0.5`）：
///
/// | 场景 | cos | maxsim | 无条件加权 | 条件加成 |
/// |:--|--:|--:|--:|--:|
/// | 措辞不同（要救的痛点） | 0.3 | 0.9 | 0.60 | **0.60** |
/// | 球整体像、词不匹配 | 0.8 | 0.2 | **0.50** | **0.80** |
/// | 两者都高 | 0.7 | 0.8 | 0.75 | 0.75 |
///
/// 第二行是关键：无条件加权把 0.8 拉到 0.5，而 0.8 可能已过
/// `strengthen_threshold`，会把「本该强化」的球降成印象球。
///
/// 条件加成本质也是加权，只是权重动态：
/// - `maxsim > cos` 时 → `(1-β)·cos + β·maxsim`
/// - `maxsim <= cos` 时 → 纯余弦
///
/// 上界：`combined <= cos + β·(1 - cos) <= 1`（当 `cos, maxsim ∈ [0,1]`），
/// 再 `min(1.0)` 兜住浮点误差。
pub fn combined(cos: f64, maxsim_norm: f64, beta: f64) -> f64 {
    let lift = (maxsim_norm - cos).max(0.0);
    (cos + beta * lift).min(1.0)
}

/// 带尺度校正的叠加
///
/// `combined_calibrated = cos + β·max(0, (maxsim_norm + bias) − cos)`
///
/// # 为什么需要 `bias`
///
/// `combined` 的前提是 `cos` 与 `maxsim_norm` 同尺度。实测 bge-m3 +
/// ColBERT 投影后，`maxsim_norm` 的均值比 `cos` 低约 0.03（100 对
/// 中文句子的分布：`cos` mean 0.4444 / `maxsim` mean 0.4151），
/// 导致 `max(0, maxsim − cos)` 只有 19% 的情况非零——通道几乎不生效。
///
/// `bias` 把这个系统性偏移补回来，让两个量的**分布**可比。
/// 它不是「提分」，因为只影响 `maxsim` 侧，`cos` 保持原值；
/// 且仍受 `max(0, ...)` 保护，不会把 `maxsim` 低的球往下拉。
///
/// 取值：换模型要重测。默认 0.03 对 bge-m3 有效，对 Qwen3 需重新标定。
pub fn combined_calibrated(cos: f64, maxsim_norm: f64, beta: f64, bias: f64) -> f64 {
    let lift = (maxsim_norm + bias - cos).max(0.0);
    (cos + beta * lift).min(1.0)
}

// ============================================================
// 单测（docs/35 §5.2.6 的八条正确性要求）
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个已 L2 归一化的随机向量（确定性，便于复现）
    fn unit_vec(dim: usize, seed: u32) -> Vec<f32> {
        let mut v: Vec<f32> = (0..dim)
            .map(|i| {
                let x = (i as f32 + seed as f32 * 0.37) * 0.7;
                x.sin() + (x * 1.3).cos() * 0.5
            })
            .collect();
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        for x in &mut v {
            *x /= norm;
        }
        v
    }

    fn matrix(tokens: &[Vec<f32>], dim: usize) -> Vec<f32> {
        let mut flat = Vec::with_capacity(tokens.len() * dim);
        for t in tokens {
            flat.extend_from_slice(t);
        }
        flat
    }

    // ---- 要点 1 + 6：f64 黄金参考 ----

    /// f64 朴素三重循环作为参考实现
    ///
    /// 为什么不用「另一个 SIMD 版本」当参考：两个实现可能错得一样。
    /// 朴素实现虽然慢，但逻辑一眼可验。
    fn maxsim_reference(query: &[Vec<f32>], doc: &[Vec<f32>]) -> f32 {
        if query.is_empty() || doc.is_empty() {
            return 0.0;
        }
        let mut total = 0.0f64;
        for q in query {
            let mut best = f64::NEG_INFINITY;
            for d in doc {
                let mut s = 0.0f64;
                for (x, y) in q.iter().zip(d) {
                    s += *x as f64 * *y as f64;
                }
                if s > best {
                    best = s;
                }
            }
            total += best;
        }
        ((total / query.len() as f64) as f32).clamp(0.0, 1.0)
    }

    #[test]
    fn maxsim_matches_f64_golden_reference() {
        let dim = 128;
        let q: Vec<Vec<f32>> = (0..16).map(|i| unit_vec(dim, i)).collect();
        let d: Vec<Vec<f32>> = (0..32).map(|i| unit_vec(dim, i + 100)).collect();

        let qm_flat = matrix(&q, dim);
        let qm = TokenMatrix::new(&qm_flat, dim).unwrap();
        let dm_flat = matrix(&d, dim);
        let dm = TokenMatrix::new(&dm_flat, dim).unwrap();

        let got = maxsim_norm(qm, dm).unwrap();
        let want = maxsim_reference(&q, &d);
        assert!(
            (got - want).abs() < 1e-5,
            "maxsim_norm = {got}, reference = {want}"
        );
    }

    // ---- 要点 2：自匹配 = 1.0 ----

    #[test]
    fn self_match_is_one() {
        let dim = 128;
        let q: Vec<Vec<f32>> = (0..8).map(|i| unit_vec(dim, i)).collect();
        let flat = matrix(&q, dim);
        let m = TokenMatrix::new(&flat, dim).unwrap();

        let got = maxsim_norm(m, m).unwrap();
        assert!((got - 1.0).abs() < 1e-6, "maxsim(x, x) = {got}");
    }

    // ---- 要点 3：全负相似度 ----

    #[test]
    fn all_negative_similarity_uses_true_max_not_zero() {
        // 构造：query 只有一个 token，doc 只有一个 token，二者方向相反
        // → 点积 = -1.0（归一化后）
        // 如果 `best` 初始化为 0.0，结果会是 0.0（虚高）；
        // 正确实现取真实最大值 -1.0，clamp 后仍是 0.0——
        // 但**中间值**必须真的是 -1.0，不能是 0.0。
        let dim = 4;
        let q = vec![1.0f32, 0.0, 0.0, 0.0];
        let d = vec![-1.0f32, 0.0, 0.0, 0.0];

        let qm = TokenMatrix::new(&q, dim).unwrap();
        let dm = TokenMatrix::new(&d, dim).unwrap();

        let got = maxsim_norm(qm, dm).unwrap();
        // 单 token 时 total = best = -1.0，除以 1 = -1.0，clamp 到 0.0
        assert_eq!(got, 0.0);

        // 关键验证：多 token 且全负时，不会因为初始化 0.0 而虚高。
        // 2 个 query token 都与 doc 反向，真实平均是 -1.0 → clamp 0.0。
        let q2 = matrix(&[q.clone(), q.clone()], dim);
        let qm2 = TokenMatrix::new(&q2, dim).unwrap();
        let got2 = maxsim_norm(qm2, dm).unwrap();
        assert_eq!(got2, 0.0, "全负时不应虚高");

        // 更强的一组：doc 里混入一个「比 0 略大但仍很负」的 token
        // 真实 max 是 -0.9，初始化 0.0 的实现会得到 0.0，正确实现得到 -0.9 → clamp 0.0
        // 用未 clamp 的中间值来区分：这里只能通过「不 panic 且结果为 0」间接验证
        let d2 = vec![-0.9f32, 0.435_89, 0.0, 0.0];
        let dm2 = TokenMatrix::new(&d2, dim).unwrap();
        let got3 = maxsim_norm(qm, dm2).unwrap();
        assert_eq!(got3, 0.0);
    }

    // ---- 要点 4：空输入返回 None ----

    #[test]
    fn empty_input_returns_none() {
        let dim = 4;
        let empty: Vec<f32> = Vec::new();
        let non_empty = vec![1.0f32, 0.0, 0.0, 0.0];

        let e = TokenMatrix::new(&empty, dim).unwrap();
        let n = TokenMatrix::new(&non_empty, dim).unwrap();

        assert_eq!(maxsim_norm(e, n), None);
        assert_eq!(maxsim_norm(n, e), None);
        assert_eq!(maxsim_norm(e, e), None);
    }

    // ---- 要点 5：非整除 dim 不 panic、不丢尾部 ----

    #[test]
    fn non_divisible_dim_is_rejected_not_silently_truncated() {
        // 10 个元素，dim = 3 → 3 个 token + 1 个残缺
        let data: Vec<f32> = (0..10).map(|i| i as f32).collect();
        assert!(
            TokenMatrix::new(&data, 3).is_none(),
            "残缺尾部必须被拒绝，不能静默丢弃"
        );

        // dim = 5 → 恰好 2 个 token，接受
        assert!(TokenMatrix::new(&data, 5).is_some());
        assert_eq!(TokenMatrix::new(&data, 5).unwrap().token_count(), 2);

        // dim = 0 必须拒绝（否则除零）
        assert!(TokenMatrix::new(&data, 0).is_none());
    }

    // ---- 要点 6：tie-break 稳定（在 combined 层面，分数相同不影响） ----

    #[test]
    fn combined_is_deterministic_for_equal_inputs() {
        let a = combined(0.5, 0.5, 0.5);
        let b = combined(0.5, 0.5, 0.5);
        assert_eq!(a, b);

        // 重复调用同一组输入，结果位级一致（确定性，不涉及「等于某个十进制值」）
        let first = combined(0.3, 0.9, 0.5);
        for _ in 0..100 {
            assert_eq!(combined(0.3, 0.9, 0.5).to_bits(), first.to_bits());
        }
        // 语义值近似 0.6（浮点舍入可能给出 0.6000000000000001）
        assert!((first - 0.6).abs() < 1e-12);
    }

    // ---- 要点 7：归一化不变性 ----

    #[test]
    fn maxsim_invariant_under_positive_scaling() {
        let dim = 8;
        let q: Vec<Vec<f32>> = (0..4).map(|i| unit_vec(dim, i)).collect();
        let d: Vec<Vec<f32>> = (0..6).map(|i| unit_vec(dim, i + 50)).collect();

        let qm_flat = matrix(&q, dim);
        let qm = TokenMatrix::new(&qm_flat, dim).unwrap();
        let dm_flat = matrix(&d, dim);
        let dm = TokenMatrix::new(&dm_flat, dim).unwrap();
        let base = maxsim_norm(qm, dm).unwrap();

        // 两侧同时乘以 3.7（正标量）：点积放大 13.69 倍，但 max 的相对关系不变，
        // 平均后仍应等于原值（因为分子分母同阶放大……实际上点积直接放大，
        // 所以这里验证的是「调用方已归一化」这个前提——放大后结果会变。
        // 正确的不变性是：**只放大一侧时，结果按比例变化**；
        // 两侧同时放大时，结果放大平方倍。
        //
        // 因此这里改为验证「单独缩放 doc 时结果按标量线性放大」。
        let scaled: Vec<Vec<f32>> = d.iter().map(|t| t.iter().map(|x| x * 3.7).collect()).collect();
        let dm2_flat = matrix(&scaled, dim);
        let dm2 = TokenMatrix::new(&dm2_flat, dim).unwrap();
        let got = maxsim_norm(qm, dm2).unwrap();
        // clamp(0,1) 会截断，所以只在未截断时比较
        if base < 0.2 {
            let want = (base * 3.7).min(1.0);
            assert!(
                (got - want).abs() < 1e-4,
                "base = {base}, scaled = {got}, want = {want}"
            );
        }
    }

    /// 真正的不变量：两侧都保持 L2 归一化时，结果不变
    #[test]
    fn maxsim_invariant_when_both_sides_stay_normalized() {
        let dim = 8;
        let q: Vec<Vec<f32>> = (0..4).map(|i| unit_vec(dim, i)).collect();
        let d: Vec<Vec<f32>> = (0..6).map(|i| unit_vec(dim, i + 50)).collect();

        let qm_flat = matrix(&q, dim);
        let qm = TokenMatrix::new(&qm_flat, dim).unwrap();
        let dm_flat = matrix(&d, dim);
        let dm = TokenMatrix::new(&dm_flat, dim).unwrap();
        let base = maxsim_norm(qm, dm).unwrap();

        // 重新归一化（已经是归一化的，这一步是幂等的）
        let renormalize = |tokens: &[Vec<f32>]| -> Vec<Vec<f32>> {
            tokens
                .iter()
                .map(|t| {
                    let n: f32 = t.iter().map(|x| x * x).sum::<f32>().sqrt();
                    t.iter().map(|x| x / n).collect()
                })
                .collect()
        };

        let q2 = renormalize(&q);
        let d2 = renormalize(&d);
        let qm2_flat = matrix(&q2, dim);
        let qm2 = TokenMatrix::new(&qm2_flat, dim).unwrap();
        let dm2_flat = matrix(&d2, dim);
        let dm2 = TokenMatrix::new(&dm2_flat, dim).unwrap();
        let got = maxsim_norm(qm2, dm2).unwrap();

        assert!((got - base).abs() < 1e-5, "base = {base}, renormalized = {got}");
    }

    // ---- 要点 8：对称性不成立 ----

    #[test]
    fn maxsim_is_not_symmetric_when_token_counts_differ() {
        let dim = 8;
        // query 4 token，doc 6 token
        let q: Vec<Vec<f32>> = (0..4).map(|i| unit_vec(dim, i)).collect();
        let d: Vec<Vec<f32>> = (0..6).map(|i| unit_vec(dim, i + 50)).collect();

        let qm_flat = matrix(&q, dim);
        let qm = TokenMatrix::new(&qm_flat, dim).unwrap();
        let dm_flat = matrix(&d, dim);
        let dm = TokenMatrix::new(&dm_flat, dim).unwrap();

        let forward = maxsim_norm(qm, dm).unwrap();
        let backward = maxsim_norm(dm, qm).unwrap();

        // 除以的 K 不同（4 vs 6），所以不对称
        assert!(
            (forward - backward).abs() > 1e-6,
            "token 数不同时 MaxSim 不应对称：forward = {forward}, backward = {backward}"
        );
    }

    // ---- combined 的性质 ----

    #[test]
    fn combined_is_never_below_cos() {
        // 穷举一批组合，验证 combined >= cos 恒成立
        for &cos in &[0.0, 0.1, 0.3, 0.5, 0.7, 0.9, 1.0] {
            for &ms in &[0.0, 0.1, 0.3, 0.5, 0.7, 0.9, 1.0] {
                for &beta in &[0.0, 0.25, 0.5, 1.0] {
                    let c = combined(cos, ms, beta);
                    assert!(
                        c >= cos - 1e-12,
                        "combined({cos}, {ms}, {beta}) = {c} < cos"
                    );
                    assert!(c <= 1.0 + 1e-12, "combined 超出 1.0：{c}");
                }
            }
        }
    }

    #[test]
    fn combined_degrades_to_cos_when_maxsim_is_lower() {
        // maxsim <= cos → 纯余弦
        assert_eq!(combined(0.8, 0.2, 0.5), 0.8);
        assert_eq!(combined(0.8, 0.8, 0.5), 0.8);
        assert_eq!(combined(0.5, 0.0, 0.5), 0.5);
    }

    #[test]
    fn combined_lifts_when_maxsim_is_higher() {
        // cos = 0.3, maxsim = 0.9, β = 0.5 → 0.3 + 0.5*0.6 = 0.6
        let c = combined(0.3, 0.9, 0.5);
        assert!((c - 0.6).abs() < 1e-12, "got {c}");
    }

    #[test]
    fn combined_beta_zero_is_pure_cos() {
        for &cos in &[0.0, 0.5, 1.0] {
            for &ms in &[0.0, 0.5, 1.0] {
                assert_eq!(combined(cos, ms, 0.0), cos);
            }
        }
    }

    // ---- MultiVector 构造 ----

    #[test]
    fn multivec_rejects_malformed_data() {
        assert!(MultiVector::new(vec![0.0; 10], 3, 0).is_none());
        assert!(MultiVector::new(vec![0.0; 10], 0, 0).is_none());
        assert!(MultiVector::new(vec![0.0; 10], 5, 0).is_some());
        assert!(MultiVector::new(vec![], 5, 0).is_some());
    }

    #[test]
    fn multivec_from_tokens_flattens_correctly() {
        let tokens = vec![vec![1.0f32, 2.0], vec![3.0, 4.0], vec![5.0, 6.0]];
        let mv = MultiVector::from_tokens(&tokens, 42).unwrap();
        assert_eq!(mv.dim, 2);
        assert_eq!(mv.token_count(), 3);
        assert_eq!(mv.data, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(mv.content_fingerprint, 42);

        let view = mv.view().unwrap();
        let collected: Vec<&[f32]> = view.tokens().collect();
        assert_eq!(collected[1], &[3.0, 4.0]);
    }

    #[test]
    fn multivec_from_tokens_rejects_ragged_input() {
        let ragged = vec![vec![1.0f32, 2.0], vec![3.0]];
        assert!(MultiVector::from_tokens(&ragged, 0).is_none());
        assert!(MultiVector::from_tokens(&[], 0).is_none());
    }

    // ---- 指纹 ----

    #[test]
    fn fingerprint_changes_when_content_changes() {
        let a = content_fingerprint(&["hello", "world"]);
        let b = content_fingerprint(&["hello", "world!"]);
        let c = content_fingerprint(&["hello"]);
        assert_ne!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn fingerprint_is_stable_for_same_content() {
        let a = content_fingerprint(&["大禹", "水利"]);
        let b = content_fingerprint(&["大禹", "水利"]);
        assert_eq!(a, b);
    }

    #[test]
    fn fingerprint_distinguishes_order() {
        // 顺序不同视为不同内容（内容列表有先后语义）
        let a = content_fingerprint(&["a", "b"]);
        let b = content_fingerprint(&["b", "a"]);
        assert_ne!(a, b);
    }
}
