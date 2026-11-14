// @ts-check
// 资源释放的回归测试。
//
// 锁的是「不抛错 + 真的释放了」两件事。不锁具体调用顺序——
// 释放顺序不影响正确性，只影响可读性。

import test from 'node:test';
import assert from 'node:assert/strict';
import * as THREE from 'three';

import { disposeMaterial, disposeObject } from '../js/dispose.js';

/** 包一层，把 dispose 调用记下来 */
function spyMaterial(extra = {}) {
    const calls = [];
    const mat = {
        dispose: () => calls.push('dispose'),
        ...extra,
    };
    return { mat, calls };
}

// ------------------------------------------------------------
// disposeMaterial
// ------------------------------------------------------------

test('disposeMaterial 释放单个材质', () => {
    const { mat, calls } = spyMaterial();
    disposeMaterial(/** @type {any} */ (mat));
    assert.deepEqual(calls, ['dispose']);
});

test('disposeMaterial 释放数组里的每一个材质', () => {
    const a = spyMaterial();
    const b = spyMaterial();
    disposeMaterial(/** @type {any} */ ([a.mat, b.mat]));
    assert.deepEqual(a.calls, ['dispose']);
    assert.deepEqual(b.calls, ['dispose']);
});

test('disposeMaterial 先释放贴图再释放材质', () => {
    const order = [];
    const map = { dispose: () => order.push('map') };
    const mat = { map, dispose: () => order.push('material') };
    disposeMaterial(/** @type {any} */ (mat));
    assert.deepEqual(order, ['map', 'material']);
});

test('disposeMaterial 容忍 null / undefined / 无贴图', () => {
    assert.doesNotThrow(() => disposeMaterial(null));
    assert.doesNotThrow(() => disposeMaterial(undefined));
    const { mat, calls } = spyMaterial({ map: null });
    disposeMaterial(/** @type {any} */ (mat));
    assert.deepEqual(calls, ['dispose']);
});

// ------------------------------------------------------------
// disposeObject
// ------------------------------------------------------------

test('disposeObject 释放 Mesh 的几何与材质', () => {
    const geo = new THREE.BufferGeometry();
    const mat = new THREE.MeshBasicMaterial();
    const mesh = new THREE.Mesh(geo, mat);

    let geoDisposed = false;
    let matDisposed = false;
    geo.addEventListener('dispose', () => { geoDisposed = true; });
    mat.addEventListener('dispose', () => { matDisposed = true; });

    disposeObject(mesh);
    assert.ok(geoDisposed, '几何未释放');
    assert.ok(matDisposed, '材质未释放');
});

test('disposeObject 释放 Points 的几何与材质', () => {
    const geo = new THREE.BufferGeometry();
    const mat = new THREE.PointsMaterial();
    const pts = new THREE.Points(geo, mat);

    let geoDisposed = false;
    let matDisposed = false;
    geo.addEventListener('dispose', () => { geoDisposed = true; });
    mat.addEventListener('dispose', () => { matDisposed = true; });

    disposeObject(pts);
    assert.ok(geoDisposed, '几何未释放');
    assert.ok(matDisposed, '材质未释放');
});

test('disposeObject 释放 Sprite 的材质（Sprite 没有 geometry）', () => {
    const mat = new THREE.SpriteMaterial();
    const sprite = new THREE.Sprite(mat);

    let matDisposed = false;
    mat.addEventListener('dispose', () => { matDisposed = true; });

    disposeObject(sprite);
    assert.ok(matDisposed, '材质未释放');
});

test('disposeObject 对 Group 不抛错（回归：刷新按钮崩溃）', () => {
    // 旧实现把 Group 和 Points 混在同一个循环里直接 `.geometry.dispose()`，
    // Group 没有 geometry → TypeError。这条测试锁住「对非叶子节点安全」。
    const group = new THREE.Group();
    group.add(new THREE.Mesh(new THREE.BufferGeometry(), new THREE.MeshBasicMaterial()));
    group.add(new THREE.Sprite(new THREE.SpriteMaterial()));

    assert.doesNotThrow(() => disposeObject(group));
});

test('disposeObject 对空 Object3D 不抛错', () => {
    assert.doesNotThrow(() => disposeObject(new THREE.Object3D()));
});

test('Group.traverse(disposeObject) 能释放整棵子树', () => {
    const group = new THREE.Group();
    const geo1 = new THREE.BufferGeometry();
    const mat1 = new THREE.MeshBasicMaterial();
    const mat2 = new THREE.SpriteMaterial();
    group.add(new THREE.Mesh(geo1, mat1));
    group.add(new THREE.Sprite(mat2));

    const disposed = new Set();
    geo1.addEventListener('dispose', () => disposed.add('geo1'));
    mat1.addEventListener('dispose', () => disposed.add('mat1'));
    mat2.addEventListener('dispose', () => disposed.add('mat2'));

    group.traverse(disposeObject);
    assert.deepEqual([...disposed].sort(), ['geo1', 'mat1', 'mat2']);
});
