// @ts-check
// 资源释放。
//
// 单独成模块的唯一理由是**可测试**：这段逻辑昨天在刷新按钮上崩过一次
// （对 `THREE.Group` 调 `.geometry.dispose()`），而它完全不需要 WebGL
// 上下文就能验证。放在 scene.js 里就永远测不到，因为 scene.js 顶层
// 就要 window / canvas / WebGLRenderer。

import * as THREE from 'three';

/**
 * 释放材质及其贴图。
 *
 * `mesh.material` 的静态类型是 `Material | Material[]`——数组材质必须逐个释放，
 * 只 dispose 外层等于泄漏。
 *
 * @param {THREE.Material | THREE.Material[] | null | undefined} m
 */
export function disposeMaterial(m) {
    if (!m) return;
    for (const mat of Array.isArray(m) ? m : [m]) {
        const map = /** @type {{ map?: THREE.Texture | null }} */ (mat).map;
        if (map) map.dispose();
        mat.dispose();
    }
}

/**
 * 释放一个 Object3D 持有的几何与材质。
 *
 * `traverse` 的回调参数类型是 `Object3D`，只有 Mesh / Points / Line / Sprite
 * 才有 geometry / material。必须用 `instanceof` 收窄——直接访问会拿到
 * `undefined` 并在 `.dispose()` 上抛错，这正是刷新按钮崩溃的根因。
 *
 * @param {THREE.Object3D} o
 */
export function disposeObject(o) {
    if (o instanceof THREE.Mesh || o instanceof THREE.Points || o instanceof THREE.Line) {
        o.geometry.dispose();
        disposeMaterial(o.material);
    } else if (o instanceof THREE.Sprite) {
        disposeMaterial(o.material);
    }
}
