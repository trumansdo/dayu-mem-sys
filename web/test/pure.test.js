// @ts-check
// 纯函数层的特征测试。
//
// 这些测试锁的是「行为」，不是实现：hashJitter 具体算出 0.37 还是 0.41 不重要，
// 重要的是「同一输入永远同一输出」和「落在 [-1,1]」。
// 布局/视觉调整只要不破坏这些不变量，测试就不该红。

import test from 'node:test';
import assert from 'node:assert/strict';

import {
    hashJitter,
    clusterJitter,
    jitterBalls,
    ballRadius,
    pixelScale,
} from '../js/pure.js';

// ------------------------------------------------------------
// hashJitter
// ------------------------------------------------------------

test('hashJitter 是确定性的：同输入必得同输出', () => {
    for (const id of ['b1', '球-abc', '', 'x'.repeat(64)]) {
        assert.equal(hashJitter(id, 1), hashJitter(id, 1));
        assert.equal(hashJitter(id, 9), hashJitter(id, 9));
    }
});

test('hashJitter 落在 [-1, 1]', () => {
    for (let i = 0; i < 500; i++) {
        const v = hashJitter(`ball-${i}`, i % 7);
        assert.ok(v >= -1 && v <= 1, `越界: ${v}`);
    }
});

test('hashJitter 不同 seed 得到不同通道', () => {
    const id = 'ball-42';
    const vals = new Set([1, 2, 3, 4].map((s) => hashJitter(id, s)));
    // 四个 seed 不应全部撞在一起
    assert.ok(vals.size >= 3, `seed 通道重合过多: ${[...vals]}`);
});

test('hashJitter 分布近似对称（均值接近 0）', () => {
    let sum = 0;
    const n = 2000;
    for (let i = 0; i < n; i++) sum += hashJitter(`ball-${i}`, 1);
    const mean = sum / n;
    assert.ok(Math.abs(mean) < 0.05, `均值偏离 0 过远: ${mean}`);
});

// ------------------------------------------------------------
// clusterJitter
// ------------------------------------------------------------

test('clusterJitter 同一格点得到同一值', () => {
    // s = 2.2，所以 x∈[0, 0.4545) 都落在格点 0
    assert.equal(clusterJitter(0.1, 0.1, 0.1, 9), clusterJitter(0.2, 0.3, 0.4, 9));
});

test('clusterJitter 跨格点得到不同值', () => {
    const a = clusterJitter(0.1, 0.1, 0.1, 9);
    const b = clusterJitter(1.5, 1.5, 1.5, 9);
    assert.notEqual(a, b);
});

test('clusterJitter 落在 [-1, 1]', () => {
    for (let i = 0; i < 300; i++) {
        const v = clusterJitter(i * 0.37, i * 0.11, -i * 0.53, 9);
        assert.ok(v >= -1 && v <= 1, `越界: ${v}`);
    }
});

// ------------------------------------------------------------
// jitterBalls
// ------------------------------------------------------------

test('jitterBalls 不修改输入数组与元素', () => {
    const balls = [
        { id: 'a', x: 1, y: 2, z: 3 },
        { id: 'b', x: -1, y: 0.5, z: 0 },
    ];
    const snapshot = JSON.parse(JSON.stringify(balls));
    const out = jitterBalls(balls);

    assert.deepEqual(balls, snapshot, '输入被就地修改');
    assert.notEqual(out[0], balls[0], '返回的应是新对象');
});

test('jitterBalls 保持顺序与长度', () => {
    const balls = Array.from({ length: 20 }, (_, i) => ({
        id: `b${i}`, x: i * 0.1, y: 0, z: 0,
    }));
    const out = jitterBalls(balls);
    assert.equal(out.length, balls.length);
    assert.deepEqual(out.map((b) => b.id), balls.map((b) => b.id));
});

test('jitterBalls 是确定性的', () => {
    const balls = [{ id: 'x', x: 0.5, y: -0.3, z: 0.8 }];
    assert.deepEqual(jitterBalls(balls), jitterBalls(balls));
});

test('jitterBalls 位移幅度在声明范围内', () => {
    // 缩放因子 k ∈ [1 - 0.32, 1 + 0.32]，个体偏移 ±0.045
    const balls = Array.from({ length: 200 }, (_, i) => ({
        id: `b${i}`, x: 1, y: 1, z: 1,
    }));
    for (const b of jitterBalls(balls)) {
        const scale = b.x - 0.045 * hashJitter(b.id, 2);
        const k = scale / 1;
        assert.ok(k >= 0.68 - 1e-9 && k <= 1.32 + 1e-9, `k 越界: ${k}`);
    }
});

// ------------------------------------------------------------
// ballRadius
// ------------------------------------------------------------

test('ballRadius 单调递增', () => {
    const logMax = Math.log1p(10);
    let prev = -Infinity;
    for (const size of [0, 0.1, 1, 2, 5, 10]) {
        const r = ballRadius(size, logMax);
        assert.ok(r > prev, `size=${size} 时半径未递增`);
        prev = r;
    }
});

test('ballRadius 的边界值', () => {
    const logMax = Math.log1p(10);
    assert.ok(Math.abs(ballRadius(0, logMax) - 0.007) < 1e-12, 'size=0 应等于基值');
    assert.ok(Math.abs(ballRadius(10, logMax) - 0.029) < 1e-12, 'size=max 应等于基值+增益');
});

test('ballRadius 永远为正', () => {
    const logMax = Math.log1p(1e6);
    for (const size of [0, 1e-9, 1, 1e6]) {
        assert.ok(ballRadius(size, logMax) > 0);
    }
});

// ------------------------------------------------------------
// pixelScale
// ------------------------------------------------------------

test('pixelScale 的已知值（900px / 50°）', () => {
    // 900 / (2·tan(25°)) = 900 / 0.93262 ≈ 965.03
    const v = pixelScale(900, 50);
    assert.ok(Math.abs(v - 965.03) < 0.5, `实际 ${v}`);
});

test('pixelScale 对视口高度线性', () => {
    assert.ok(Math.abs(pixelScale(1800, 50) - 2 * pixelScale(900, 50)) < 1e-9);
});

test('pixelScale 随 fov 增大而减小', () => {
    assert.ok(pixelScale(900, 90) < pixelScale(900, 50));
});

test('pixelScale 默认 fov 为 50', () => {
    assert.equal(pixelScale(900), pixelScale(900, 50));
});
