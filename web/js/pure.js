// @ts-check
// 纯函数层：不碰 WebGL、不碰 DOM、不碰模块级可变状态。
//
// 抽出来的唯一目的是可测试。scene.js 里 29 个模块级 `let` 让整个文件
// 无法在 node 下 import（顶层就要 window / WebGL 上下文），
// 但这些计算本身跟渲染无关——它们是「给定输入必得同一输出」的数学。
//
// 任何新增的、不需要 Three.js 的计算都应该放这里。

/**
 * 确定性伪随机（FNV-1a）。
 *
 * 同一个 id 每次刷新得到同一个偏移——星图不能每次加载都换个形状。
 *
 * @param {string} id 参与哈希的字符串（球 id）
 * @param {number} seed 额外种子，用于同一 id 取多个独立通道
 * @returns {number} [-1, 1] 区间的确定性伪随机值
 */
export function hashJitter(id, seed) {
    let h = 2166136261;
    for (let i = 0; i < id.length; i++) {
        h ^= id.charCodeAt(i);
        h = Math.imul(h, 16777619);
    }
    h ^= seed;
    h = Math.imul(h, 16777619);
    h ^= h >>> 13;
    return ((h >>> 0) / 4294967296) * 2 - 1;
}

/**
 * 低频团簇噪声。
 *
 * 按空间格点（而非球 id）取哈希：同一格里的球得到同一个偏移，
 * 于是它们整体被推近或推远，形成团块与空洞。这是「错落」的来源。
 *
 * @param {number} x
 * @param {number} y
 * @param {number} z
 * @param {number} seed
 * @returns {number} [-1, 1]
 */
export function clusterJitter(x, y, z, seed) {
    const s = 2.2;
    const cells = [Math.floor(x * s), Math.floor(y * s), Math.floor(z * s), seed];
    let h = 2166136261;
    for (const v of cells) {
        h ^= v & 0xffff;
        h = Math.imul(h, 16777619);
        h ^= (v >> 16) & 0xffff;
        h = Math.imul(h, 16777619);
    }
    h ^= h >>> 13;
    return ((h >>> 0) / 4294967296) * 2 - 1;
}

/**
 * @typedef {object} PositionedBall
 * @property {string} id
 * @property {number} x
 * @property {number} y
 * @property {number} z
 */

/**
 * 位置扰动：把均匀球壳打散成有疏有密的云团。
 *
 * 半径重映射已在 Rust 布局层（`layout::redistribute_radial`）完成——
 * 那里能保留力导向算出的方向，前端再做一次只会二次扭曲。
 * 这里只做轻微扰动：团簇 ±22% 制造疏密，个体 ±10% 打破整齐。
 *
 * @template {PositionedBall} T
 * @param {T[]} balls
 * @returns {T[]} 新数组，元素是带扰动坐标的浅拷贝
 */
export function jitterBalls(balls) {
    return balls.map((b) => {
        const cluster = 1 + 0.22 * clusterJitter(b.x, b.y, b.z, 9);
        const k = (1 + 0.10 * hashJitter(b.id, 1)) * cluster;
        return {
            ...b,
            x: b.x * k + 0.045 * hashJitter(b.id, 2),
            y: b.y * k + 0.045 * hashJitter(b.id, 3),
            z: b.z * k + 0.045 * hashJitter(b.id, 4),
        };
    });
}

/** 球半径的固定基值与对数增益（世界单位） */
const RADIUS_BASE = 0.007;
const RADIUS_GAIN = 0.022;

/**
 * 球半径：世界单位。
 *
 * 对数缩尺：5000 球时线性缩尺会把差异完全抹平（几乎全是 maxSize 附近），
 * 只有 log 才能让「核心 8px、边缘 1-2px」的层次露出来。
 *
 * @param {number} sizeEffective 该球的有效强度
 * @param {number} logMax `log1p(最大强度)`，由调用方预计算避免重复求对数
 * @returns {number} 世界单位半径
 */
export function ballRadius(sizeEffective, logMax) {
    return RADIUS_BASE + RADIUS_GAIN * (Math.log1p(sizeEffective) / logMax);
}

/**
 * 世界单位 → 屏幕像素的换算系数：`视口高 / (2·tan(fov/2))`。
 *
 * @param {number} viewportHeight 视口高度（CSS 像素）
 * @param {number} [fovDeg=50] 相机垂直视场角（度）
 * @returns {number}
 */
export function pixelScale(viewportHeight, fovDeg = 50) {
    const fov = (fovDeg * Math.PI) / 180;
    return viewportHeight / (2 * Math.tan(fov / 2));
}
