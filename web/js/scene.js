// 大禹记忆网络 · Three.js 场景
//
// 与 Rust 的分工：Rust 只负责「数据是什么」，本文件负责「怎么画」。
// 所有几何与材质都在这里，Rust 侧只传数组。
//
// 为什么用 InstancedMesh：5000 个球如果各建一个 Mesh，
// 每帧 5000 次 draw call 直接掉到 10fps。实例化后只有 1 次。

import * as THREE from '/three.module.js';

/** @type {THREE.WebGLRenderer | null} */
let renderer = null;
/** @type {THREE.Scene | null} */
let scene = null;
/** @type {THREE.PerspectiveCamera | null} */
let camera = null;
/** @type {THREE.InstancedMesh | null} */
let ballMesh = null;
/** @type {THREE.LineSegments | null} */
let pipeLines = null;
/** @type {THREE.InstancedMesh | null} */
let glowMesh = null;
/** 上一帧的球数据，高亮时需要用它的坐标 */
let lastBalls = [];
/** @type {number | null} */
let rafId = null;

// 拾取：实例索引 → 球 id 的映射，以及外部回调
/** @type {string[]} */
let ballIds = [];
/** @type {((id: string) => void) | null} */
let pickCallback = null;
/** @type {{x:number, y:number}} */
const downPos = { x: 0, y: 0 };

// 相机轨道状态（自实现，避免多引一份 OrbitControls）
const orbit = {
    theta: 0.6,
    phi: 1.1,
    radius: 3.2,
    dragging: false,
    lastX: 0,
    lastY: 0,
};

/** 球的状态 → 颜色 */
const STATUS_COLOR = {
    active: new THREE.Color(0x4fa8ff),
    archived: new THREE.Color(0x3a4150),
    contested: new THREE.Color(0xffb454),
    deleted: new THREE.Color(0x552222),
};

/**
 * 初始化场景。可重复调用（重复调用会重建）。
 * @param {HTMLCanvasElement} canvas
 */
export function initScene(canvas) {
    disposeScene();

    renderer = new THREE.WebGLRenderer({ canvas, antialias: true });
    renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));

    scene = new THREE.Scene();
    scene.background = new THREE.Color(0x0a0c10);

    camera = new THREE.PerspectiveCamera(50, 1, 0.01, 100);
    updateCamera();

    // 环境光 + 一个方向光：纯环境光会让球看起来是平的
    scene.add(new THREE.AmbientLight(0xffffff, 0.55));
    const dir = new THREE.DirectionalLight(0xffffff, 0.8);
    dir.position.set(1, 1, 1);
    scene.add(dir);

    bindInteraction(canvas);
    resize(canvas);

    const loop = () => {
        rafId = requestAnimationFrame(loop);
        if (renderer && scene && camera) {
            renderer.render(scene, camera);
        }
    };
    loop();
}

/**
 * 重建球与管道。
 * @param {Array<{id:string,x:number,y:number,z:number,size:number,size_effective:number,lit_count:number,status:string}>} balls
 * @param {Array<{a:string,b:string,w:number}>} pipes
 */
export function setGraph(balls, pipes) {
    if (!scene) return;
    lastBalls = balls;

    // --- 球 ---
    if (ballMesh) {
        scene.remove(ballMesh);
        ballMesh.geometry.dispose();
        ballMesh.material.dispose();
        ballMesh = null;
    }

    if (balls.length > 0) {
        // 半径：按 size_effective 的平方根压缩，避免一个大球吃掉整个视野
        const maxSize = Math.max(...balls.map((b) => b.size_effective), 1e-6);
        const geom = new THREE.SphereGeometry(1, 12, 10);
        const mat = new THREE.MeshStandardMaterial({
            roughness: 0.45,
            metalness: 0.1,
        });
        ballMesh = new THREE.InstancedMesh(geom, mat, balls.length);
        ballMesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);

        const m = new THREE.Matrix4();
        const color = new THREE.Color();

        balls.forEach((b, i) => {
            const r = 0.012 + 0.05 * Math.sqrt(b.size_effective / maxSize);
            m.makeScale(r, r, r);
            m.setPosition(b.x, b.y, b.z);
            ballMesh.setMatrixAt(i, m);

            // 颜色 = 状态色 × 点亮强度
            const base = STATUS_COLOR[b.status] ?? STATUS_COLOR.active;
            const lit = 1 + Math.log1p(b.lit_count) * 0.25;
            color.copy(base).multiplyScalar(Math.min(lit, 2.2));
            ballMesh.setColorAt(i, color);
        });

        ballMesh.instanceMatrix.needsUpdate = true;
        if (ballMesh.instanceColor) ballMesh.instanceColor.needsUpdate = true;
        scene.add(ballMesh);
        // 实例索引与 balls 下标一一对应，拾取时靠它反查
        ballIds = balls.map((b) => b.id);
    } else {
        ballIds = [];
    }

    // --- 管道 ---
    if (pipeLines) {
        scene.remove(pipeLines);
        pipeLines.geometry.dispose();
        pipeLines.material.dispose();
        pipeLines = null;
    }

    if (pipes.length > 0 && balls.length > 0) {
        const pos = new Map(balls.map((b) => [b.id, b]));
        const verts = [];
        for (const p of pipes) {
            const a = pos.get(p.a);
            const b = pos.get(p.b);
            if (!a || !b) continue; // 端点被 limit 截断时跳过
            verts.push(a.x, a.y, a.z, b.x, b.y, b.z);
        }
        if (verts.length > 0) {
            const geom = new THREE.BufferGeometry();
            geom.setAttribute('position', new THREE.Float32BufferAttribute(verts, 3));
            const mat = new THREE.LineBasicMaterial({
                color: 0x2a3444,
                transparent: true,
                opacity: 0.55,
            });
            pipeLines = new THREE.LineSegments(geom, mat);
            scene.add(pipeLines);
        }
    }
}

/**
 * 高亮一次召回的球。
 *
 * 用独立的 InstancedMesh 叠一层光晕，而不是改 `instanceColor`：
 * 改颜色需要记住原色再恢复，高亮/取消/再高亮的交错调用很容易漏恢复，
 * 叠一层则只需清空重建。
 *
 * @param {string[]} ballIds 要高亮的球
 * @param {number} [durationMs] 自动清除的时长；0 表示一直保留
 */
export function highlightBalls(ballIds, durationMs = 0) {
    if (!scene) return;
    clearGlow();

    const ids = new Set(ballIds);
    const picked = lastBalls.filter((b) => ids.has(b.id));
    if (picked.length === 0) return;

    const maxSize = Math.max(...lastBalls.map((b) => b.size_effective), 1e-6);
    const geom = new THREE.SphereGeometry(1, 12, 10);
    const mat = new THREE.MeshBasicMaterial({
        color: 0x7fe3ff,
        transparent: true,
        opacity: 0.35,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
    });
    glowMesh = new THREE.InstancedMesh(geom, mat, picked.length);

    const m = new THREE.Matrix4();
    picked.forEach((b, i) => {
        // 比本体大 60%，形成光晕而不是遮盖
        const r = (0.012 + 0.05 * Math.sqrt(b.size_effective / maxSize)) * 1.6;
        m.makeScale(r, r, r);
        m.setPosition(b.x, b.y, b.z);
        glowMesh.setMatrixAt(i, m);
    });
    glowMesh.instanceMatrix.needsUpdate = true;
    scene.add(glowMesh);

    if (durationMs > 0) {
        setTimeout(clearGlow, durationMs);
    }
}

/** 清除高亮层 */
export function clearHighlight() {
    clearGlow();
}

function clearGlow() {
    if (glowMesh) {
        if (scene) scene.remove(glowMesh);
        glowMesh.geometry.dispose();
        glowMesh.material.dispose();
        glowMesh = null;
    }
}

/** 释放所有 GPU 资源 */
export function disposeScene() {
    if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
    }
    clearGlow();
    lastBalls = [];
    if (ballMesh) {
        ballMesh.geometry.dispose();
        ballMesh.material.dispose();
        ballMesh = null;
    }
    if (pipeLines) {
        pipeLines.geometry.dispose();
        pipeLines.material.dispose();
        pipeLines = null;
    }
    if (renderer) {
        renderer.dispose();
        renderer = null;
    }
    scene = null;
    camera = null;
}

/**
 * 注册点击拾取回调。传 `null` 取消。
 * @param {((id: string) => void) | null} cb
 */
export function onPick(cb) {
    pickCallback = cb;
}

/**
 * 场景自检快照（调试用）
 *
 * “页面全黑”这类问题从外部只能靠截图看，而截图看不出到底是
 * 「没数据」「没画」「画到相机背后」哪一种。把内部计数暴露出来，
 * 就能用一行 JSON 区分：
 *
 *   calls = 0        → 渲染循环没跑
 *   balls = 0        → setGraph 没被调到，或传了空数组
 *   triangles = 0    → 几何建了但没进渲染队列
 *   都有值但看不见   → 相机/矩阵问题
 */
export function sceneDiag() {
    return {
        hasRenderer: !!renderer,
        hasCamera: !!camera,
        cameraPos: camera
            ? [
                  +camera.position.x.toFixed(3),
                  +camera.position.y.toFixed(3),
                  +camera.position.z.toFixed(3),
              ]
            : null,
        drawCalls: renderer ? renderer.info.render.calls : -1,
        triangles: renderer ? renderer.info.render.triangles : -1,
        ballCount: ballMesh ? ballMesh.count : -1,
        pipeSegments: pipeLines
            ? pipeLines.geometry.attributes.position.count / 2
            : -1,
        canvas: renderer
            ? [renderer.domElement.clientWidth, renderer.domElement.clientHeight]
            : null,
    };
}

// 暴露到 window，CDP 探针与手动调试都能直接用
window.__sceneDiag = sceneDiag;

/**
 * 画布尺寸变化时调用。
 * @param {HTMLCanvasElement} canvas
 */
export function resize(canvas) {
    if (!renderer || !camera) return;
    const w = canvas.clientWidth || 1;
    const h = canvas.clientHeight || 1;
    renderer.setSize(w, h, false);
    camera.aspect = w / h;
    camera.updateProjectionMatrix();
}

// ------------------------------------------------------------
// 内部
// ------------------------------------------------------------

function updateCamera() {
    if (!camera) return;
    const { theta, phi, radius } = orbit;
    camera.position.set(
        radius * Math.sin(phi) * Math.cos(theta),
        radius * Math.cos(phi),
        radius * Math.sin(phi) * Math.sin(theta)
    );
    camera.lookAt(0, 0, 0);
}

function bindInteraction(canvas) {
    canvas.addEventListener('pointerdown', (e) => {
        orbit.dragging = true;
        orbit.lastX = e.clientX;
        orbit.lastY = e.clientY;
        downPos.x = e.clientX;
        downPos.y = e.clientY;
        canvas.setPointerCapture(e.pointerId);
    });

    canvas.addEventListener('pointermove', (e) => {
        if (!orbit.dragging) return;
        const dx = e.clientX - orbit.lastX;
        const dy = e.clientY - orbit.lastY;
        orbit.lastX = e.clientX;
        orbit.lastY = e.clientY;
        orbit.theta -= dx * 0.006;
        // 限制俯仰角，避免翻到球体背面产生镜像感
        orbit.phi = Math.max(0.15, Math.min(Math.PI - 0.15, orbit.phi - dy * 0.006));
        updateCamera();
    });

    canvas.addEventListener('pointerup', (e) => {
        orbit.dragging = false;
        canvas.releasePointerCapture(e.pointerId);
        // 位移小于阈值视为点击而非拖拽：拖拽旋转时不该触发选中
        const moved = Math.hypot(e.clientX - downPos.x, e.clientY - downPos.y);
        if (moved < 4) {
            pickAt(canvas, e.clientX, e.clientY);
        }
    });

    canvas.addEventListener(
        'wheel',
        (e) => {
            e.preventDefault();
            orbit.radius = Math.max(1.2, Math.min(8, orbit.radius + e.deltaY * 0.0015));
            updateCamera();
        },
        { passive: false }
    );
}

/**
 * 屏幕坐标 → 场景拾取
 *
 * `InstancedMesh` 的 `intersectObject` 只返回 `instanceId`，
 * 靠 `ballIds` 反查真实 id。
 */
function pickAt(canvas, clientX, clientY) {
    if (!ballMesh || !camera || !renderer) return;

    const rect = canvas.getBoundingClientRect();
    const ndc = new THREE.Vector2(
        ((clientX - rect.left) / rect.width) * 2 - 1,
        -((clientY - rect.top) / rect.height) * 2 + 1
    );
    const ray = new THREE.Raycaster();
    ray.setFromCamera(ndc, camera);

    const hits = ray.intersectObject(ballMesh, false);
    if (hits.length === 0) return;

    const idx = hits[0].instanceId;
    if (idx == null) return;
    const id = ballIds[idx];
    if (id && pickCallback) {
        pickCallback(id);
    }
}
