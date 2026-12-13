//! 图布局：把 N 维语义空间压到 3D 坐标
//!
//! 三步：
//! 1. **随机投影** 1024 → 16 维（Johnson–Lindenstrauss，固定种子）
//! 2. **幂迭代 PCA** 求前 3 主成分，投影到 3D
//! 3. **力导向细化** 80 轮：斥力（八叉树 Barnes-Hut）+ 引力（管道 w 加权）
//!
//! 为什么固定种子：坐标每次启动都变，用户无法「记住某个球在哪」。
//! 固定种子 + 确定性算法 = 同一份图永远长同一个形状。
//!
//! 为什么第 3 步用管道 `w` 做引力：`w` 是「关联强度」，
//! 强关联应该靠近——这比纯 MDS 更符合系统的语义。
//!
//! 本模块是纯函数：不碰存储、不碰 HTTP，输入球与管道，输出坐标。
//! 所以 5000 球的布局可以脱离服务器单独跑基准。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use dayu_domain::types::{Ball, BallId, Pipe};

/// 随机投影后的维度
const PROJECTION_DIM: usize = 16;
/// 幂迭代次数
const POWER_ITERATIONS: usize = 50;
/// 力导向迭代轮数
const FORCE_ROUNDS: usize = 80;
/// Barnes-Hut 精度阈值：越小越精确越慢
const THETA: f64 = 0.8;
/// 斥力强度
const REPULSION: f64 = 1.0;
/// 引力强度（相对斥力）
const ATTRACTION: f64 = 0.15;
/// 每轮步长衰减
const STEP_DECAY: f64 = 0.97;
/// 向心力强度
///
/// 3D 力导向的斥力是累计的（Barnes-Hut 汇总所有点），中心点被四面推开，
/// 结果所有节点都贴到边界，球心是空的。
///
/// 加一个 `-k·pos` 的向心力（胡克弹簧），与斥力形成平衡：
/// 平衡态下中心密、边缘疏，且**距离语义完整保留**——不像事后重排半径
/// 那样把「谁靠近谁」的信息丢掉。
///
/// 强度必须远小于斥力：太大整团会缩成一个点，太小则中心仍然空。
const GRAVITY: f64 = 0.06;

/// 三维坐标
pub type Point3 = [f64; 3];

/// 一次布局的产物
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// 球 id → 归一化到单位球的坐标
    pub positions: HashMap<BallId, Point3>,
    /// 参与布局的球数
    pub ball_count: usize,
    /// 布局耗时（毫秒）
    pub duration_ms: u64,
}

/// 计算布局
///
/// 输入为空或只有 1 个球时返回单点布局，不 panic——空图是合法状态。
/// embedding 维度不一致的球会被跳过（切模型期间可能出现），并记一条 warn。
pub fn compute(balls: &[Ball], pipes: &[Pipe]) -> Layout {
    let started = std::time::Instant::now();

    // 只保留有 embedding 的球；维度以第一个有效球为准
    let mut valid: Vec<(&Ball, &[f32])> = Vec::with_capacity(balls.len());
    let mut dim: Option<usize> = None;
    for b in balls {
        if b.embedding.is_empty() {
            continue;
        }
        match dim {
            None => {
                dim = Some(b.embedding.len());
                valid.push((b, b.embedding.as_slice()));
            }
            Some(d) if d == b.embedding.len() => valid.push((b, b.embedding.as_slice())),
            Some(d) => {
                tracing::warn!(ball = b.id.0, expected = d, actual = b.embedding.len(), "布局跳过维度不一致的球");
            }
        }
    }

    if valid.is_empty() {
        return Layout {
            positions: HashMap::new(),
            ball_count: 0,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }
    if valid.len() == 1 {
        let mut positions = HashMap::new();
        positions.insert(valid[0].0.id, [0.0, 0.0, 0.0]);
        return Layout {
            positions,
            ball_count: 1,
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    // 1. 随机投影到 16 维
    let projected: Vec<Vec<f64>> = valid
        .iter()
        .map(|(_, e)| project(e, PROJECTION_DIM))
        .collect();

    // 2. 幂迭代求前 3 主成分
    let components = top_components(&projected, 3);

    // 3. 投影到 3D
    let mut points: Vec<Point3> = projected
        .iter()
        .map(|p| {
            let mut out = [0.0f64; 3];
            for (k, comp) in components.iter().enumerate() {
                out[k] = dot(p, comp);
            }
            out
        })
        .collect();
    normalize_unit_sphere(&mut points);

    // 4. 力导向细化
    let index: HashMap<BallId, usize> = valid
        .iter()
        .enumerate()
        .map(|(i, (b, _))| (b.id, i))
        .collect();
    let edges: Vec<(usize, usize, f64)> = pipes
        .iter()
        .filter_map(|p| {
            let a = *index.get(&p.a)?;
            let b = *index.get(&p.b)?;
            if a == b {
                return None;
            }
            Some((
                a,
                b,
                p.pipe_base_thickness
                    .clamp(0.0, 1.0),
            ))
        })
        .collect();

    refine(&mut points, &edges);

    let positions: HashMap<BallId, Point3> = valid
        .iter()
        .enumerate()
        .map(|(i, (b, _))| (b.id, points[i]))
        .collect();

    Layout {
        positions,
        ball_count: valid.len(),
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

// ============================================================
// 随机投影
// ============================================================

/// 固定种子的伪随机数（SplitMix64）
///
/// 用自己实现的而不是 `rand`：投影矩阵必须跨平台、跨版本完全一致，
/// 依赖库换实现就会让所有坐标漂移。
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// [-1, 1) 的浮点
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() as f64 / u64::MAX as f64) * 2.0 - 1.0
    }
}

/// 随机投影到 `dim` 维
///
/// 矩阵元素由「投影维度索引 + 输入维度索引」哈希得到，与球无关——
/// 这样同一份投影矩阵对所有球一致，球之间的相对距离才保持。
fn project(v: &[f32], dim: usize) -> Vec<f64> {
    let mut out = vec![0.0f64; dim];
    let norm = (dim as f64).sqrt();
    for (k, slot) in out.iter_mut().enumerate() {
        let mut rng = SplitMix64(0x5EED_0000 ^ (k as u64).wrapping_mul(0x9E37_79B9));
        let mut acc = 0.0f64;
        for &x in v {
            acc += x as f64 * rng.next_f64();
        }
        // 除以 sqrt(dim) 保持期望范数不变
        *slot = acc / norm;
    }
    out
}

// ============================================================
// 幂迭代 PCA
// ============================================================

/// 求前 `k` 个主成分（幂迭代 + 收缩）
///
/// 每求出一个主成分后，从数据里减掉它在该方向上的投影，
/// 再求下一个——这样得到的是前 k 个互相正交的方向。
fn top_components(data: &[Vec<f64>], k: usize) -> Vec<Vec<f64>> {
    let dim = data[0].len();
    let mut residual: Vec<Vec<f64>> = data.to_vec();
    let mut components = Vec::with_capacity(k);

    for c in 0..k {
        // 初始向量用不同种子，避免多个主成分收敛到同一方向
        let mut v: Vec<f64> = {
            let mut rng = SplitMix64(0xC0FF_EE00 ^ c as u64);
            (0..dim)
                .map(|_| rng.next_f64())
                .collect()
        };
        normalize(&mut v);

        for _ in 0..POWER_ITERATIONS {
            let mut next = vec![0.0f64; dim];
            for row in &residual {
                let proj = dot(row, &v);
                for (j, &x) in row.iter().enumerate() {
                    next[j] += x * proj;
                }
            }
            if normalize(&mut next) < 1e-12 {
                break; // 残差已经退化，没有更多主成分
            }
            v = next;
        }

        // 收缩：减掉数据在 v 方向上的分量
        for row in &mut residual {
            let proj = dot(row, &v);
            for (j, x) in row.iter_mut().enumerate() {
                *x -= proj * v[j];
            }
        }
        components.push(v);
    }

    components
}

// ============================================================
// 力导向
// ============================================================

/// 八叉树节点
struct OctNode {
    center: Point3,
    half: f64,
    /// 子树内点的质心
    mass_center: Point3,
    /// 子树内点的数量
    count: usize,
    children: Option<Box<[OctNode; 8]>>,
    /// 叶子节点持有的点索引（非叶为空）
    point: Option<usize>,
}

impl OctNode {
    fn new(center: Point3, half: f64) -> Self {
        Self {
            center,
            half,
            mass_center: [0.0; 3],
            count: 0,
            children: None,
            point: None,
        }
    }

    fn octant(&self, p: Point3) -> usize {
        let mut o = 0;
        for (k, (&pv, &cv)) in p
            .iter()
            .zip(self.center.iter())
            .enumerate()
        {
            if pv >= cv {
                o |= 1 << k;
            }
        }
        o
    }

    fn child_center(&self, octant: usize) -> Point3 {
        let h = self.half / 2.0;
        [
            self.center[0] + if octant & 1 != 0 { h } else { -h },
            self.center[1] + if octant & 2 != 0 { h } else { -h },
            self.center[2] + if octant & 4 != 0 { h } else { -h },
        ]
    }
}

/// 八叉树最大深度。
///
/// 没有这个上限时，两个坐标完全相同的点会永远落在同一个 octant：
/// `half` 一路减半直到浮点下溢，`child_center` 不再变化，`insert` 无限递归
/// 直到线程栈溢出（实测 31 个球即可触发）。
///
/// 24 层对单位球意味着格边长约 1.2e-7，远小于任何有意义的视觉差异；
/// 更深的点必然是重合或超出 f64 分辨率的点，丢弃它们不影响布局。
const MAX_OCTREE_DEPTH: u32 = 24;

/// 构建八叉树（迭代式插入，避免深递归）
fn build_octree(points: &[Point3]) -> OctNode {
    // 边界：包住所有点的立方体
    let mut min = [f64::MAX; 3];
    let mut max = [f64::MIN; 3];
    for p in points {
        for (k, (lo, hi)) in min
            .iter_mut()
            .zip(max.iter_mut())
            .enumerate()
        {
            *lo = lo.min(p[k]);
            *hi = hi.max(p[k]);
        }
    }
    let mut half = 0.5f64;
    let mut center = [0.0; 3];
    for (k, c) in center.iter_mut().enumerate() {
        *c = (min[k] + max[k]) / 2.0;
        half = half.max((max[k] - min[k]) / 2.0);
    }
    // 稍微放大，避免边界点落在立方体外
    half *= 1.01;

    let mut root = OctNode::new(center, half);
    for (i, &p) in points.iter().enumerate() {
        insert(&mut root, p, i, 0);
    }
    accumulate_mass(&mut root);
    root
}

fn insert(node: &mut OctNode, p: Point3, idx: usize, depth: u32) {
    // 深度上限：重合点或超出浮点分辨率的点，丢弃。
    // 丢弃是安全的——`build_nodes` 会为缺失位置给确定性占位坐标。
    //
    // 只记一次：`refine` 的 80 轮里每轮都重建八叉树，重合点每次插入都会
    // 走到这里。不抑制的话，8.9 万球的库能把日志撑到十几 MB，而这条信息
    // 对定位问题没有增量价值——第一次就够了。
    if depth >= MAX_OCTREE_DEPTH {
        static DEPTH_WARNED: AtomicBool = AtomicBool::new(false);
        if !DEPTH_WARNED.swap(true, Ordering::Relaxed) {
            tracing::debug!(
                ball = idx,
                depth,
                "八叉树达到深度上限，丢弃重合点（后续同类不再记录）"
            );
        }
        return;
    }

    // 空叶子：直接放
    if node.count == 0 && node.children.is_none() {
        node.point = Some(idx);
        node.count = 1;
        node.mass_center = p;
        return;
    }

    // 已有单点且无子节点：分裂后把原点下推
    if node.children.is_none() {
        let old = node
            .point
            .take()
            .expect("count>0 必有 point");
        let old_p = node.mass_center;
        let children: Box<[OctNode; 8]> =
            Box::new(std::array::from_fn(|o| OctNode::new(node.child_center(o), node.half / 2.0)));
        node.children = Some(children);
        node.count = 0;

        let o = node.octant(old_p);
        let children = node
            .children
            .as_mut()
            .expect("刚创建");
        children[o].point = Some(old);
        children[o].count = 1;
        children[o].mass_center = old_p;
        node.count = 1;
    }

    // 插入新点
    let o = node.octant(p);
    let children = node
        .children
        .as_mut()
        .expect("上面保证有子节点");
    insert(&mut children[o], p, idx, depth + 1);
    node.count += 1;
}

/// 自底向上累计质心
fn accumulate_mass(node: &mut OctNode) {
    let Some(children) = node.children.as_mut() else {
        return; // 叶子：mass_center 已在 insert 里设好
    };
    let mut sum = [0.0f64; 3];
    let mut count = 0usize;
    for c in children.iter_mut() {
        accumulate_mass(c);
        if c.count > 0 {
            for (k, s) in sum.iter_mut().enumerate() {
                *s += c.mass_center[k] * c.count as f64;
            }
            count += c.count;
        }
    }
    if count > 0 {
        for (k, mc) in node
            .mass_center
            .iter_mut()
            .enumerate()
        {
            *mc = sum[k] / count as f64;
        }
        node.count = count;
    }
}

/// 累加 `p` 受到的斥力（Barnes-Hut 近似）
fn repulsion(node: &OctNode, p: Point3, self_idx: usize, acc: &mut Point3) {
    if node.count == 0 {
        return;
    }

    let d = [p[0] - node.mass_center[0], p[1] - node.mass_center[1], p[2] - node.mass_center[2]];
    let dist2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    let size = node.half * 2.0;

    // 重合点：`d` 是零向量时斥力恒为 0，两点永远分不开，80 轮细化白跑。
    // 用索引派生一个确定性单位向量——既打破对称，又保证同一份图每次
    // 启动都长成同一个形状（本模块的核心不变量）。
    if dist2 < 1e-18 {
        if node.children.is_none() && node.point == Some(self_idx) {
            return;
        }
        let mut h = (self_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut v = [0.0f64; 3];
        for k in 0..3 {
            h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h ^= h >> 32;
            v[k] = (h & 0xFFFF) as f64 / 65535.0 - 0.5;
        }
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-9);
        let scale = node.count as f64 * 8.0;
        for k in 0..3 {
            acc[k] += v[k] / len * scale;
        }
        return;
    }

    // 远场近似：尺寸/距离 < θ 时把整棵子树当成一个质点
    if node.children.is_none() || size / dist2.sqrt().max(1e-9) < THETA {
        // 叶子且是自己：跳过（不自斥）
        if node.children.is_none() && node.point == Some(self_idx) {
            return;
        }
        let inv = 1.0 / dist2.max(1e-6);
        let f = node.count as f64 * inv;
        acc[0] += d[0] * f;
        acc[1] += d[1] * f;
        acc[2] += d[2] * f;
        return;
    }

    for c in node
        .children
        .as_ref()
        .expect("非叶必有子节点")
        .iter()
    {
        repulsion(c, p, self_idx, acc);
    }
}

/// 力导向细化
fn refine(points: &mut [Point3], edges: &[(usize, usize, f64)]) {
    let n = points.len();
    if n < 2 {
        return;
    }
    let mut step: f64 = 0.1;
    let mut disp = vec![[0.0f64; 3]; n];

    for _ in 0..FORCE_ROUNDS {
        let tree = build_octree(points);

        // 斥力
        for i in 0..n {
            let mut acc = [0.0f64; 3];
            repulsion(&tree, points[i], i, &mut acc);
            for k in 0..3 {
                disp[i][k] = acc[k] * REPULSION;
            }
        }

        // 引力（按管道粗细加权）
        for &(a, b, w) in edges {
            let d = [points[a][0] - points[b][0], points[a][1] - points[b][1], points[a][2] - points[b][2]];
            let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2])
                .sqrt()
                .max(1e-6);
            let f = dist * ATTRACTION * (0.2 + w);
            for k in 0..3 {
                let pull = d[k] / dist * f;
                disp[a][k] -= pull;
                disp[b][k] += pull;
            }
        }

        // 向心力：把点拉回中心，与斥力形成平衡，使中心有密度
        for i in 0..n {
            for k in 0..3 {
                disp[i][k] -= points[i][k] * GRAVITY;
            }
        }

        // 应用位移，单步不超过 step
        for i in 0..n {
            let len = (disp[i][0] * disp[i][0] + disp[i][1] * disp[i][1] + disp[i][2] * disp[i][2]).sqrt();
            if len < 1e-12 {
                continue;
            }
            let scale = step.min(len) / len;
            for k in 0..3 {
                points[i][k] += disp[i][k] * scale;
            }
        }

        normalize_unit_sphere(points);
        step *= STEP_DECAY;
    }
}

// ============================================================
// 向量工具
// ============================================================

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| x * y)
        .sum()
}

/// 归一化，返回归一化前的长度
fn normalize(v: &mut [f64]) -> f64 {
    let len = v
        .iter()
        .map(|x| x * x)
        .sum::<f64>()
        .sqrt();
    if len > 1e-12 {
        for x in v.iter_mut() {
            *x /= len;
        }
    }
    len
}

/// 把所有点缩放到单位球内（保持相对形状）
fn normalize_unit_sphere(points: &mut [Point3]) {
    let mut max = 0.0f64;
    for p in points.iter() {
        let d = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        max = max.max(d);
    }
    if max > 1e-12 {
        for p in points.iter_mut() {
            for v in p.iter_mut() {
                *v /= max;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_domain::types::BallStatus;

    fn ball(id: u64, seed: u64, dim: usize) -> Ball {
        let mut rng = SplitMix64(seed);
        let mut embedding = vec![0.0f32; dim];
        for x in embedding.iter_mut() {
            *x = rng.next_f64() as f32;
        }
        normalize_f32(&mut embedding);
        Ball {
            id: BallId(id),
            embedding,
            ball_stored_size: 1.0,
            ball_size_ceiling: 10.0,
            content_list: Vec::new(),
            content_list_max: 10,
            last_watered: chrono::Utc::now(),
            ball_stability: 7.0,
            lit_count: 0,
            status: BallStatus::Active,
            domain: None,
            created_at: chrono::Utc::now(),
            schema_version: 1,
            revision: 0,
        }
    }

    fn normalize_f32(v: &mut [f32]) {
        let len = v
            .iter()
            .map(|x| (*x as f64) * (*x as f64))
            .sum::<f64>()
            .sqrt();
        if len > 1e-12 {
            for x in v.iter_mut() {
                *x = (*x as f64 / len) as f32;
            }
        }
    }

    #[test]
    fn empty_input_yields_empty_layout() {
        let l = compute(&[], &[]);
        assert_eq!(l.ball_count, 0);
        assert!(l.positions.is_empty());
    }

    #[test]
    fn single_ball_sits_at_origin() {
        let l = compute(&[ball(1, 1, 32)], &[]);
        assert_eq!(l.ball_count, 1);
        assert_eq!(l.positions[&BallId(1)], [0.0, 0.0, 0.0]);
    }

    /// 回归：两个 embedding 完全相同的球曾让八叉树无限递归，栈溢出打崩整个服务。
    ///
    /// 根因：`octant` 用 `>=` 判定，两个坐标相同的点永远落在同一子节点；
    /// `half` 一路减半到浮点下溢后 `child_center` 不再变化，`insert` 永不返回。
    #[test]
    fn coincident_points_do_not_overflow() {
        // 三个球共享同一 embedding → 投影后坐标完全重合
        let shared = ball(1, 7, 32);
        let mut balls = vec![shared.clone(), shared.clone(), shared.clone()];
        for (i, b) in balls.iter_mut().enumerate() {
            b.id = BallId(i as u64);
        }
        let l = compute(&balls, &[]);
        // 不崩即通过；重合点被深度上限丢弃，至少保留一个
        assert!(l.ball_count >= 1, "至少保留一个球的位置");
    }

    #[test]
    fn layout_is_deterministic() {
        // 同一份输入两次运行必须得到完全相同的坐标——
        // 否则用户每次刷新都看到不同形状，可视化就失去意义。
        let balls: Vec<Ball> = (0..20)
            .map(|i| ball(i, i + 1, 32))
            .collect();
        let pipes = vec![Pipe {
            id: dayu_domain::types::PipeId(1),
            a: BallId(0),
            b: BallId(1),
            pipe_base_thickness: 0.8,
            pipe_stability: 7.0,
            last_blocked_at: None,
            blocked_pass_count_stored: 0,
            last_flowed: chrono::Utc::now(),
            source: dayu_domain::types::PipeSource::NewBall,
            status: dayu_domain::types::PipeStatus::Active,
            revision: 0,
        }];
        let a = compute(&balls, &pipes);
        let b = compute(&balls, &pipes);
        for (id, pa) in &a.positions {
            let pb = b.positions[id];
            for k in 0..3 {
                assert!((pa[k] - pb[k]).abs() < 1e-12, "球 {id:?} 坐标不确定：{pa:?} vs {pb:?}");
            }
        }
    }

    #[test]
    fn all_points_inside_unit_sphere() {
        let balls: Vec<Ball> = (0..50)
            .map(|i| ball(i, i + 7, 64))
            .collect();
        let l = compute(&balls, &[]);
        for (id, p) in &l.positions {
            let d = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
            assert!(d <= 1.0001, "球 {id:?} 超出单位球：{d}");
        }
    }

    #[test]
    fn dimension_mismatch_is_skipped() {
        let good = ball(1, 1, 32);
        let bad = ball(2, 2, 64); // 维度不同
        let l = compute(&[good, bad], &[]);
        assert_eq!(l.ball_count, 1);
        assert!(
            l.positions
                .contains_key(&BallId(1))
        );
        assert!(
            !l.positions
                .contains_key(&BallId(2))
        );
    }

    #[test]
    fn empty_embedding_is_skipped() {
        let mut b = ball(1, 1, 32);
        b.embedding.clear();
        let l = compute(&[b], &[]);
        assert_eq!(l.ball_count, 0);
    }

    #[test]
    fn five_thousand_balls_complete_quickly() {
        // 5000 球必须在 3s 内完成——超过这个量级可视化就不可用了。
        let balls: Vec<Ball> = (0..5000)
            .map(|i| ball(i, i + 1, 128))
            .collect();
        let l = compute(&balls, &[]);
        assert_eq!(l.ball_count, 5000);
        assert!(l.duration_ms < 3000, "5000 球布局耗时 {}ms，超过 3s", l.duration_ms);
    }
}
