// 大禹记忆网络 · Three.js 场景
//
// 与 Rust 的分工：Rust 只负责「数据是什么」，本文件负责「怎么画」。
// 所有几何与材质都在这里，Rust 侧只传数组。
//
// 视觉基调：深空 + 星点。球不是「蓝色小方块」，而是悬在星空里的星——
// 以白为基色，靠亮度与光晕表达强度，而不是靠色相。
//
// 为什么球用 InstancedMesh：5000 个球如果各建一个 Mesh，
// 每帧 5000 次 draw call 直接掉到 10fps。实例化后只有 1 次。
// 光晕同理，但用 Points + 自定义 shader——PointsMaterial 的 size 是全局
// 统一值，表达不了「大球光晕大、小球光晕小」。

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
/** @type {THREE.Points | null} */
let glowPoints = null;
/** @type {THREE.Points | null} */
let starField = null;
/** @type {THREE.InstancedMesh | null} */
let highlightMesh = null;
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

// 自动旋转：默认缓慢自转，用户一碰就停，松手 2.5 秒后接着转。
// 用「暂停到期时间」而不是布尔值：拖动过程中反复 pointerdown/up 时，
// 只需要不断推迟恢复时刻，不用维护额外状态。
const autoRotate = {
    enabled: true,
    /** @type {number} 时间戳，到这个时刻之后恢复 */
    resumeAt: 0,
    speed: 0.0012, // rad / frame ≈ 4°/s，88 秒一圈
    delayMs: 2500,
};

/** 球的状态 → 基色（白色系，靠亮度而不是色相区分强度） */
const STATUS_TINT = {
    active: [1.0, 1.0, 1.0],
    archived: [0.40, 0.44, 0.50],
    contested: [1.0, 0.84, 0.58],
    deleted: [0.34, 0.18, 0.18],
};

/** 光晕着色器：世界单位尺寸 + 径向衰减 */
const GLOW_VERT = `
attribute float aSize;
attribute vec3 aColor;
varying vec3 vColor;
uniform float uPixelScale;
void main() {
    vColor = aColor;
    vec4 mv = modelViewMatrix * vec4(position, 1.0);
    // aSize 是世界单位直径；uPixelScale = 视口高 / (2·tan(fov/2))，
    // 所以 /-mv.z 之后得到的就是屏幕像素大小，随距离自然缩放。
    gl_PointSize = aSize * uPixelScale / max(-mv.z, 0.001);
    gl_Position = projectionMatrix * mv;
}
`;

const GLOW_FRAG = `
varying vec3 vColor;
void main() {
    vec2 d = gl_PointCoord - 0.5;
    float dist = length(d);
    if (dist > 0.5) discard;
    // pow 让核心更集中：不加这一层是均匀圆盘，加了才像星光
    float a = pow(smoothstep(0.5, 0.0, dist), 2.2);
    gl_FragColor = vec4(vColor * a, a);
}
`;

/**
 * 初始化场景。可重复调用（重复调用会重建）。
 * @param {HTMLCanvasElement} canvas
 */
export function initScene(canvas) {
    disposeScene();

    renderer = new THREE.WebGLRenderer({ canvas, antialias: true, alpha: false });
    renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
    // 球是自发光语义，ACES 让叠加后的高光不至于一片死白
    renderer.toneMapping = THREE.ACESFilmicToneMapping;
    renderer.toneMappingExposure = 1.1;

    scene = new THREE.Scene();
    scene.background = makeBackgroundTexture();

    camera = new THREE.PerspectiveCamera(50, 1, 0.01, 200);
    updateCamera();

    // 星空：给空间一个尺度参照，也让纯黑的背景有层次
    starField = makeStarField();
    scene.add(starField);

    bindInteraction(canvas);
    resize(canvas);

    const loop = () => {
        rafId = requestAnimationFrame(loop);
        if (!renderer || !scene || !camera) return;

        // 自动旋转：拖动中不转；松手后等 resumeAt 到点再转
        if (
            autoRotate.enabled &&
            !orbit.dragging &&
            performance.now() >= autoRotate.resumeAt
        ) {
            orbit.theta += autoRotate.speed;
            updateCamera();
        }

        renderer.render(scene, camera);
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
    disposeBalls();

    if (balls.length > 0) {
        // 半径：按 size_effective 的平方根压缩，避免一个大球吃掉整个视野。
        // 上限 0.027 是刻意压小的——球大了就没有「星」的感觉，只剩一堆圆片。
        const maxSize = Math.max(...balls.map((b) => b.size_effective), 1e-6);
        const geom = new THREE.SphereGeometry(1, 12, 10);
        // Basic 而不是 Standard：球自己发光，不该被场景灯光塑形
        const mat = new THREE.MeshBasicMaterial({ vertexColors: true });
        ballMesh = new THREE.InstancedMesh(geom, mat, balls.length);
        ballMesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);

        const m = new THREE.Matrix4();
        const color = new THREE.Color();

        balls.forEach((b, i) => {
            const r = ballRadius(b.size_effective, maxSize);
            m.makeScale(r, r, r);
            m.setPosition(b.x, b.y, b.z);
            ballMesh.setMatrixAt(i, m);
            ballMesh.setColorAt(i, ballColor(b, maxSize, color));
        });

        ballMesh.instanceMatrix.needsUpdate = true;
        if (ballMesh.instanceColor) ballMesh.instanceColor.needsUpdate = true;
        scene.add(ballMesh);
        // 实例索引与 balls 下标一一对应，拾取时靠它反查
        ballIds = balls.map((b) => b.id);

        // --- 光晕（星光）---
        glowPoints = makeGlowPoints(balls, maxSize);
        scene.add(glowPoints);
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
            // 管道要能看见但不能抢戏：偏冷的浅灰蓝 + 低透明度，
            // 在深空背景上像一层薄雾，而不是一张网格
            const mat = new THREE.LineBasicMaterial({
                color: 0x8fa4c0,
                transparent: true,
                opacity: 0.18,
                blending: THREE.AdditiveBlending,
                depthWrite: false,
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
 * @param {string[]} ids 要高亮的球
 * @param {number} [durationMs] 自动清除的时长；0 表示一直保留
 */
export function highlightBalls(ids, durationMs = 0) {
    if (!scene) return;
    clearGlow();

    const wanted = new Set(ids);
    const picked = lastBalls.filter((b) => wanted.has(b.id));
    if (picked.length === 0) return;

    const maxSize = Math.max(...lastBalls.map((b) => b.size_effective), 1e-6);
    const geom = new THREE.SphereGeometry(1, 12, 10);
    const mat = new THREE.MeshBasicMaterial({
        color: 0xa8dcff,
        transparent: true,
        opacity: 0.30,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
    });
    highlightMesh = new THREE.InstancedMesh(geom, mat, picked.length);

    const m = new THREE.Matrix4();
    picked.forEach((b, i) => {
        // 比本体大 2.4 倍，形成光晕而不是遮盖
        const r = ballRadius(b.size_effective, maxSize) * 2.4;
        m.makeScale(r, r, r);
        m.setPosition(b.x, b.y, b.z);
        highlightMesh.setMatrixAt(i, m);
    });
    highlightMesh.instanceMatrix.needsUpdate = true;
    scene.add(highlightMesh);

    if (durationMs > 0) {
        setTimeout(clearGlow, durationMs);
    }
}

/** 清除高亮层 */
export function clearHighlight() {
    clearGlow();
}

/** 释放所有 GPU 资源 */
export function disposeScene() {
    if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
    }
    clearGlow();
    lastBalls = [];
    disposeBalls();
    if (pipeLines) {
        pipeLines.geometry.dispose();
        pipeLines.material.dispose();
        pipeLines = null;
    }
    if (starField) {
        if (scene) scene.remove(starField);
        starField.geometry.dispose();
        starField.material.dispose();
        starField = null;
    }
    if (renderer) {
        renderer.dispose();
        renderer = null;
    }
    if (scene && scene.background && scene.background.isTexture) {
        scene.background.dispose();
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
        theta: +orbit.theta.toFixed(4),
        autoRotate: autoRotate.enabled && performance.now() >= autoRotate.resumeAt,
        drawCalls: renderer ? renderer.info.render.calls : -1,
        triangles: renderer ? renderer.info.render.triangles : -1,
        ballCount: ballMesh ? ballMesh.count : -1,
        glowCount: glowPoints ? glowPoints.geometry.attributes.position.count : -1,
        starCount: starField ? starField.geometry.attributes.position.count : -1,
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
    // 光晕的像素换算依赖视口高度，窗口一变就得跟着改
    if (glowPoints) {
        glowPoints.material.uniforms.uPixelScale.value = pixelScale(h);
    }
}

// ------------------------------------------------------------
// 内部：几何与材质
// ------------------------------------------------------------

/** 世界单位 → 屏幕像素的换算系数（视口高 / (2·tan(fov/2))） */
function pixelScale(viewportHeight) {
    const fov = (camera?.fov ?? 50) * (Math.PI / 180);
    return viewportHeight / (2 * Math.tan(fov / 2));
}

/** 球半径：世界单位 */
function ballRadius(sizeEffective, maxSize) {
    return 0.007 + 0.020 * Math.sqrt(sizeEffective / maxSize);
}

/**
 * 球颜色：白色基色 × 亮度
 *
 * 亮度由两部分组成——本身有多强（size_effective 归一化）与被打亮过多少次
 * （lit_count）。两者都用压缩函数（sqrt / log1p），否则少数大球会把
 * 其余全部压成灰点。
 */
function ballColor(b, maxSize, out) {
    const tint = STATUS_TINT[b.status] ?? STATUS_TINT.active;
    const strength = Math.sqrt(b.size_effective / maxSize);
    const litBoost = Math.min(1 + Math.log1p(b.lit_count) * 0.18, 1.5);
    const k = Math.min(0.55 + 0.45 * strength, 1.0) * litBoost;
    out.setRGB(
        Math.min(tint[0] * k, 1),
        Math.min(tint[1] * k, 1),
        Math.min(tint[2] * k, 1)
    );
    return out;
}

/** 深空背景：中心略亮、边缘近黑的径向渐变 */
function makeBackgroundTexture() {
    const size = 512;
    const c = document.createElement('canvas');
    c.width = c.height = size;
    const ctx = c.getContext('2d');
    const g = ctx.createRadialGradient(
        size / 2,
        size / 2,
        0,
        size / 2,
        size / 2,
        size / 2
    );
    g.addColorStop(0, '#141a26');
    g.addColorStop(0.45, '#0b0f17');
    g.addColorStop(1, '#04050a');
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, size, size);

    const tex = new THREE.CanvasTexture(c);
    tex.colorSpace = THREE.SRGBColorSpace;
    return tex;
}

/**
 * 星空：球壳上均匀撒点
 *
 * 半径 18~40 远大于球群尺度（约 2），所以视差几乎为零，看起来就是
 * 一片贴在天球上的固定星野——转动时缓慢掠过，正是想要的效果。
 */
function makeStarField(count = 4000) {
    const pos = new Float32Array(count * 3);
    const col = new Float32Array(count * 3);

    for (let i = 0; i < count; i++) {
        const r = 18 + Math.random() * 22;
        // 球面均匀采样：u 均匀取 [-1,1]，phi = acos(u)
        const u = Math.random() * 2 - 1;
        const phi = Math.acos(u);
        const theta = Math.random() * Math.PI * 2;
        pos[i * 3] = r * Math.sin(phi) * Math.cos(theta);
        pos[i * 3 + 1] = r * Math.cos(phi);
        pos[i * 3 + 2] = r * Math.sin(phi) * Math.sin(theta);

        // 亮度幂分布：大部分很暗，少数很亮，才有疏密感
        const b = 0.15 + Math.pow(Math.random(), 2.5) * 0.85;
        col[i * 3] = b * 0.92;
        col[i * 3 + 1] = b * 0.96;
        col[i * 3 + 2] = b;
    }

    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.BufferAttribute(pos, 3));
    geom.setAttribute('color', new THREE.BufferAttribute(col, 3));

    const mat = new THREE.PointsMaterial({
        size: 0.12,
        sizeAttenuation: true,
        vertexColors: true,
        transparent: true,
        opacity: 0.9,
        depthWrite: false,
        blending: THREE.AdditiveBlending,
    });
    return new THREE.Points(geom, mat);
}

/** 每个球一颗发光点：大小按球大小，颜色按球亮度 */
function makeGlowPoints(balls, maxSize) {
    const n = balls.length;
    const pos = new Float32Array(n * 3);
    const size = new Float32Array(n);
    const col = new Float32Array(n * 3);
    const c = new THREE.Color();

    balls.forEach((b, i) => {
        pos[i * 3] = b.x;
        pos[i * 3 + 1] = b.y;
        pos[i * 3 + 2] = b.z;

        const r = ballRadius(b.size_effective, maxSize);
        // 光晕直径约本体 6 倍：太小看不出光，太大糊成一团
        size[i] = r * 6;

        ballColor(b, maxSize, c);
        // 光晕比本体亮一档，才有「核心 + 弥散」的层次
        col[i * 3] = Math.min(c.r * 1.25, 1);
        col[i * 3 + 1] = Math.min(c.g * 1.25, 1);
        col[i * 3 + 2] = Math.min(c.b * 1.25, 1);
    });

    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.BufferAttribute(pos, 3));
    geom.setAttribute('aSize', new THREE.BufferAttribute(size, 1));
    geom.setAttribute('aColor', new THREE.BufferAttribute(col, 3));

    const h = renderer?.domElement.clientHeight || 900;
    const mat = new THREE.ShaderMaterial({
        vertexShader: GLOW_VERT,
        fragmentShader: GLOW_FRAG,
        uniforms: { uPixelScale: { value: pixelScale(h) } },
        transparent: true,
        depthWrite: false,
        blending: THREE.AdditiveBlending,
    });

    return new THREE.Points(geom, mat);
}

function disposeBalls() {
    if (ballMesh) {
        if (scene) scene.remove(ballMesh);
        ballMesh.geometry.dispose();
        ballMesh.material.dispose();
        ballMesh = null;
    }
    if (glowPoints) {
        if (scene) scene.remove(glowPoints);
        glowPoints.geometry.dispose();
        glowPoints.material.dispose();
        glowPoints = null;
    }
}

function clearGlow() {
    if (highlightMesh) {
        if (scene) scene.remove(highlightMesh);
        highlightMesh.geometry.dispose();
        highlightMesh.material.dispose();
        highlightMesh = null;
    }
}

// ------------------------------------------------------------
// 内部：相机与交互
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

/** 用户动过之后推迟自动旋转恢复 */
function postponeAutoRotate() {
    autoRotate.resumeAt = performance.now() + autoRotate.delayMs;
}

function bindInteraction(canvas) {
    canvas.addEventListener('pointerdown', (e) => {
        orbit.dragging = true;
        orbit.lastX = e.clientX;
        orbit.lastY = e.clientY;
        downPos.x = e.clientX;
        downPos.y = e.clientY;
        canvas.setPointerCapture(e.pointerId);
        postponeAutoRotate();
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
        postponeAutoRotate();
    });

    canvas.addEventListener('pointerup', (e) => {
        orbit.dragging = false;
        canvas.releasePointerCapture(e.pointerId);
        postponeAutoRotate();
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
            postponeAutoRotate();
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
