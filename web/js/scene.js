// 大禹记忆网络 · Three.js 场景 ——「深空星图」
//
// 与 Rust 的分工：Rust 只负责「数据是什么」，本文件负责「怎么画」。
// 所有几何与材质都在这里，Rust 侧只传数组。
//
// 视觉基调：不是「黑底 + 白点」，而是有厚度、有层次、会呼吸的深空。
//   · 背景  深空蓝紫渐变 + 星云 + 三层景深星点（近景带十字星芒）
//   · 节点  内核发光 + 半透明外壳（玻璃感），亮度表达强度而非色相
//   · 连线  中间亮两端透明的渐变，配沿轨道流动的光点
//   · 选中  呼吸脉冲 + 行星环，其余节点变暗聚焦
//
// 性能：5000 球必须靠实例化/点精灵，draw call 控制在 ~10 个。
// 没有 addons（只有 three.module.js 单文件），所有特效手写 shader。

import * as THREE from '/three.module.js';

// ------------------------------------------------------------
// 模块状态
// ------------------------------------------------------------

/** @type {THREE.WebGLRenderer | null} */
let renderer = null;
/** @type {THREE.Scene | null} */
let scene = null;
/** @type {THREE.PerspectiveCamera | null} */
let camera = null;
/** 球与连线的父容器：整体漂浮靠它，而不是动每个顶点 */
let world = null;
/** @type {THREE.InstancedMesh | null} 球内核 */
let ballMesh = null;
/** @type {THREE.InstancedMesh | null} 球外壳（玻璃感） */
let shellMesh = null;
/** @type {THREE.Points | null} 球的光晕 */
let glowPoints = null;
/** @type {THREE.LineSegments | null} 连线 */
let pipeLines = null;
/** @type {THREE.Points | null} 连线上的流光 */
let flowPoints = null;
/** @type {THREE.Points | null} 星点（三层合一） */
let starField = null;
/** @type {THREE.Mesh | null} 星云 */
let nebula = null;
/** @type {THREE.Group | null} 选中特效组（脉冲壳 + 行星环） */
let selectFx = null;

/** 上一帧的球数据，高亮/悬停时需要用它的坐标 */
let lastBalls = [];
/** 每颗球的原始颜色，选中变暗时用来恢复 */
let ballBaseColors = [];
/** 球 id → 下标，悬停时反查 */
let ballIndexById = new Map();
/** 每个球的邻接边（下标对），悬停时点亮 */
let adjacency = new Map();
/** @type {number | null} */
let rafId = null;

// 拾取
/** @type {string[]} */
let ballIds = [];
/** @type {((id: string) => void) | null} */
let pickCallback = null;
/** @type {{x:number, y:number}} */
const downPos = { x: 0, y: 0 };
let lastHoverAt = 0;
let hoveredId = null;

// 相机轨道
const orbit = {
    theta: 0.6,
    phi: 1.1,
    radius: 3.2,
    dragging: false,
    lastX: 0,
    lastY: 0,
};

// 自动旋转：默认缓慢自转，用户一碰就停，松手后恢复
const autoRotate = {
    enabled: true,
    resumeAt: 0,
    speed: 0.0012,
    delayMs: 2500,
};

// 选中特效的动画状态
const selectState = {
    /** 当前选中的球下标，-1 表示无 */
    index: -1,
    /** @type {{x:number,y:number,z:number,size:number}|null} */
    ball: null,
    /** 从 0 到 1 的入场进度 */
    t: 0,
};

// ------------------------------------------------------------
// 视觉常量（想调观感改这里）
// ------------------------------------------------------------

/** 球的状态 → 基色（休眠偏冷暗，活跃偏亮青白） */
const STATUS_TINT = {
    active: [0.82, 0.92, 1.0],
    archived: [0.30, 0.34, 0.42],
    contested: [1.0, 0.84, 0.58],
    deleted: [0.30, 0.16, 0.18],
};

/** 外壳颜色：冰蓝到星云紫之间按亮度插值 */
const SHELL_COOL = new THREE.Color(0x4a7fd4);
const SHELL_WARM = new THREE.Color(0xb08cff);

const COLOR_PIPE = new THREE.Color(0x6f9bd1);
const COLOR_FLOW = new THREE.Color(0xd6ecff);

/** 每条边拆成几段来画渐变 */
const PIPE_SEGMENTS = 6;

// ------------------------------------------------------------
// Shader：通用发光点
// ------------------------------------------------------------

/**
 * 顶点着色器：世界单位尺寸 + 可选星芒标记
 *
 * `gl_PointSize = aSize * uPixelScale / -mv.z`：aSize 是世界单位，
 * 除以视深后得到屏幕像素，所以大球光晕大、小球光晕小，且随距离自动缩放。
 * `PointsMaterial` 的 size 是全局统一值，做不到这一点。
 */
const POINT_VERT = `
attribute float aSize;
attribute vec3 aColor;
attribute float aSpike;
varying vec3 vColor;
varying float vSpike;
uniform float uPixelScale;
void main() {
    vColor = aColor;
    vSpike = aSpike;
    vec4 mv = modelViewMatrix * vec4(position, 1.0);
    gl_PointSize = aSize * uPixelScale / max(-mv.z, 0.001);
    gl_Position = projectionMatrix * mv;
}
`;

/**
 * 片元着色器：径向衰减 + 可选十字星芒
 *
 * 没有 `pow` 那一步就是均匀圆盘；加了才有「核心集中、边缘柔和」的星感。
 * 星芒只在 aSpike=1 的近景星上出现，用两个轴向拉伸的高斯叠加——
 * 相机衍射的真实形态（十字/六角），不是画上去的贴图。
 */
const POINT_FRAG = `
varying vec3 vColor;
varying float vSpike;
void main() {
    vec2 p = gl_PointCoord - 0.5;
    float d = length(p);
    if (d > 0.5) discard;

    float core = pow(smoothstep(0.5, 0.0, d), 2.2);

    float spike = 0.0;
    if (vSpike > 0.5) {
        // 水平与垂直两条细长高斯
        float hx = exp(-abs(p.y) * 42.0) * exp(-abs(p.x) * 5.0);
        float vy = exp(-abs(p.x) * 42.0) * exp(-abs(p.y) * 5.0);
        spike = max(hx, vy) * 0.85;
    }

    float a = clamp(core + spike, 0.0, 1.0);
    gl_FragColor = vec4(vColor * a, a);
}
`;

/** 发光点材质 */
function makePointMaterial() {
    return new THREE.ShaderMaterial({
        vertexShader: POINT_VERT,
        fragmentShader: POINT_FRAG,
        uniforms: { uPixelScale: { value: pixelScale(currentHeight()) } },
        transparent: true,
        depthWrite: false,
        blending: THREE.AdditiveBlending,
    });
}

// ------------------------------------------------------------
// 生命周期
// ------------------------------------------------------------

/**
 * 初始化场景。可重复调用（重复调用会重建）。
 * @param {HTMLCanvasElement} canvas
 */
export function initScene(canvas) {
    disposeScene();

    renderer = new THREE.WebGLRenderer({ canvas, antialias: true, alpha: false });
    renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
    // 叠加的高光很多，ACES 能压住过曝，让亮部有层次而不是一片死白
    renderer.toneMapping = THREE.ACESFilmicToneMapping;
    renderer.toneMappingExposure = 1.15;

    scene = new THREE.Scene();
    scene.background = makeBackgroundTexture();

    camera = new THREE.PerspectiveCamera(50, 1, 0.01, 400);
    updateCamera();

    // 世界容器：整体缓慢漂浮靠它
    world = new THREE.Group();
    scene.add(world);

    nebula = makeNebula();
    scene.add(nebula);

    starField = makeStarField();
    scene.add(starField);

    bindInteraction(canvas);
    resize(canvas);

    const loop = () => {
        rafId = requestAnimationFrame(loop);
        if (!renderer || !scene || !camera) return;
        const now = performance.now();

        // 自动旋转
        if (
            autoRotate.enabled &&
            !orbit.dragging &&
            now >= autoRotate.resumeAt
        ) {
            orbit.theta += autoRotate.speed;
            updateCamera();
        }

        // 整体极慢漂浮：位移 + 微转，制造「悬在宇宙里」的感觉
        if (world) {
            world.position.y = Math.sin(now * 0.00021) * 0.045;
            world.position.x = Math.sin(now * 0.00017 + 1.7) * 0.035;
            world.rotation.z = Math.sin(now * 0.00013) * 0.012;
        }

        // 星云反向极慢自转，与星点形成视差
        if (nebula) nebula.rotation.z = -now * 0.000006;

        // 流光沿轨道推进
        updateFlow(now);

        // 选中特效：脉冲 + 行星环
        updateSelectFx(now);

        renderer.render(scene, camera);
    };
    loop();
}

/**
 * 重建球与连线。
 * @param {Array<{id:string,x:number,y:number,z:number,size:number,size_effective:number,lit_count:number,status:string}>} balls
 * @param {Array<{a:string,b:string,w:number}>} pipes
 */
export function setGraph(balls, pipes) {
    if (!scene || !world) return;
    lastBalls = balls;

    const maxSize = Math.max(...balls.map((b) => b.size_effective), 1e-6);
    buildBalls(balls, maxSize);
    buildPipes(balls, pipes, maxSize);
    rebuildAdjacency(balls, pipes);

    // 数据换了，之前的选中/悬停都失效
    selectState.index = -1;
    selectState.ball = null;
    clearSelectFx();
    hoveredId = null;
}

/** 球：内核 + 外壳 + 光晕 */
function buildBalls(balls, maxSize) {
    disposeBalls();
    ballBaseColors = [];

    if (balls.length === 0) {
        ballIds = [];
        ballIndexById = new Map();
        return;
    }

    const geom = new THREE.SphereGeometry(1, 14, 12);
    // 注意：不要开 vertexColors。InstancedMesh 的 setColorAt 走
    // USE_INSTANCING_COLOR 宏，跟 vertexColors 是两套机制；同时开会因为
    // 几何体没有 color attribute 而把球渲染成全黑。
    const coreMat = new THREE.MeshBasicMaterial();
    ballMesh = new THREE.InstancedMesh(geom, coreMat, balls.length);
    ballMesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);

    const shellMat = new THREE.MeshBasicMaterial({
        transparent: true,
        opacity: 0.16,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
    });
    shellMesh = new THREE.InstancedMesh(geom.clone(), shellMat, balls.length);
    shellMesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);

    const m = new THREE.Matrix4();
    const color = new THREE.Color();
    const shellColor = new THREE.Color();

    const glowPos = new Float32Array(balls.length * 3);
    const glowSize = new Float32Array(balls.length);
    const glowCol = new Float32Array(balls.length * 3);
    const glowSpike = new Float32Array(balls.length);

    balls.forEach((b, i) => {
        const r = ballRadius(b.size_effective, maxSize);

        m.makeScale(r, r, r);
        m.setPosition(b.x, b.y, b.z);
        ballMesh.setMatrixAt(i, m);

        // 外壳稍大，形成玻璃包裹感
        const rs = r * 1.55;
        m.makeScale(rs, rs, rs);
        shellMesh.setMatrixAt(i, m);

        const c = ballColor(b, maxSize, color);
        ballMesh.setColorAt(i, c);
        ballBaseColors.push(c.clone());

        // 外壳颜色随亮度在冰蓝与星云紫之间插值：越亮越偏紫，
        // 视觉上像不同温度的恒星
        const strength = Math.sqrt(b.size_effective / maxSize);
        shellColor.copy(SHELL_COOL).lerp(SHELL_WARM, 0.25 + strength * 0.6);
        shellMesh.setColorAt(i, shellColor);

        glowPos[i * 3] = b.x;
        glowPos[i * 3 + 1] = b.y;
        glowPos[i * 3 + 2] = b.z;
        glowSize[i] = r * 6.5;
        // 光晕比内核亮一档，形成「核心 + 弥散」层次
        glowCol[i * 3] = Math.min(c.r * 1.3 + 0.08, 1);
        glowCol[i * 3 + 1] = Math.min(c.g * 1.3 + 0.08, 1);
        glowCol[i * 3 + 2] = Math.min(c.b * 1.3 + 0.10, 1);
        glowSpike[i] = 0;
    });

    ballMesh.instanceMatrix.needsUpdate = true;
    if (ballMesh.instanceColor) ballMesh.instanceColor.needsUpdate = true;
    shellMesh.instanceMatrix.needsUpdate = true;
    if (shellMesh.instanceColor) shellMesh.instanceColor.needsUpdate = true;

    world.add(ballMesh);
    world.add(shellMesh);

    const gGeom = new THREE.BufferGeometry();
    gGeom.setAttribute('position', new THREE.BufferAttribute(glowPos, 3));
    gGeom.setAttribute('aSize', new THREE.BufferAttribute(glowSize, 1));
    gGeom.setAttribute('aColor', new THREE.BufferAttribute(glowCol, 3));
    gGeom.setAttribute('aSpike', new THREE.BufferAttribute(glowSpike, 1));
    glowPoints = new THREE.Points(gGeom, makePointMaterial());
    world.add(glowPoints);

    ballIds = balls.map((b) => b.id);
    ballIndexById = new Map(ballIds.map((id, i) => [id, i]));
}

/** 连线：渐变 + 流光 */
function buildPipes(balls, pipes, maxSize) {
    if (pipeLines) {
        world.remove(pipeLines);
        pipeLines.geometry.dispose();
        pipeLines.material.dispose();
        pipeLines = null;
    }
    if (flowPoints) {
        world.remove(flowPoints);
        flowPoints.geometry.dispose();
        flowPoints.material.dispose();
        flowPoints = null;
    }

    if (pipes.length === 0 || balls.length === 0) return;

    const byId = new Map(balls.map((b) => [b.id, b]));
    const pos = [];
    const col = [];
    const flowPos = [];
    const flowSize = [];
    const flowCol = [];
    const flowSpike = [];

    for (const p of pipes) {
        const a = byId.get(p.a);
        const b = byId.get(p.b);
        if (!a || !b) continue; // 端点被 limit 截断时跳过

        // 端点颜色：取两端球色的中间调，让线「属于」它连的两颗星
        const ca = ballColor(a, maxSize, new THREE.Color());
        const cb = ballColor(b, maxSize, new THREE.Color());
        const mid = ca.clone().lerp(cb, 0.5);

        // 拆段做渐变：alpha 在两端为 0、中间最亮（sin 曲线）
        for (let s = 0; s < PIPE_SEGMENTS; s++) {
            const t0 = s / PIPE_SEGMENTS;
            const t1 = (s + 1) / PIPE_SEGMENTS;
            const k0 = Math.sin(Math.PI * t0);
            const k1 = Math.sin(Math.PI * t1);

            pos.push(
                a.x + (b.x - a.x) * t0,
                a.y + (b.y - a.y) * t0,
                a.z + (b.z - a.z) * t0,
                a.x + (b.x - a.x) * t1,
                a.y + (b.y - a.y) * t1,
                a.z + (b.z - a.z) * t1
            );
            col.push(
                mid.r * k0, mid.g * k0, mid.b * k0,
                mid.r * k1, mid.g * k1, mid.b * k1
            );
        }

        // 流光：每条边一个点，初始 t 随机错开，避免所有光点同步闪
        flowPos.push(a.x, a.y, a.z);
        flowSize.push(0.014 + 0.016 * Math.min(p.w, 1));
        flowCol.push(COLOR_FLOW.r, COLOR_FLOW.g, COLOR_FLOW.b);
        flowSpike.push(0);
    }

    if (pos.length === 0) return;

    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.Float32BufferAttribute(pos, 3));
    geom.setAttribute('color', new THREE.Float32BufferAttribute(col, 3));
    const mat = new THREE.LineBasicMaterial({
        vertexColors: true,
        transparent: true,
        opacity: 0.42,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
    });
    pipeLines = new THREE.LineSegments(geom, mat);
    world.add(pipeLines);

    const fGeom = new THREE.BufferGeometry();
    fGeom.setAttribute('position', new THREE.Float32BufferAttribute(flowPos, 3));
    fGeom.setAttribute('aSize', new THREE.Float32BufferAttribute(flowSize, 1));
    fGeom.setAttribute('aColor', new THREE.Float32BufferAttribute(flowCol, 3));
    fGeom.setAttribute('aSpike', new THREE.Float32BufferAttribute(flowSpike, 1));
    flowPoints = new THREE.Points(fGeom, makePointMaterial());
    // 流光位置每帧变，标记为动态
    fGeom.attributes.position.setUsage(THREE.DynamicDrawUsage);
    world.add(flowPoints);

    // 记录每条边的端点与相位，供 updateFlow 推进
    flowEdges = [];
    let idx = 0;
    for (const p of pipes) {
        const a = byId.get(p.a);
        const b = byId.get(p.b);
        if (!a || !b) continue;
        flowEdges.push({
            ax: a.x, ay: a.y, az: a.z,
            bx: b.x, by: b.y, bz: b.z,
            // 权重越大流得越快，直观表达「强关联传得更勤」
            speed: 0.00018 + 0.00042 * Math.min(p.w, 1),
            phase: Math.random(),
        });
        idx++;
    }
}

/** 每条边的几何与相位，updateFlow 用 */
let flowEdges = [];

/** 推进流光 */
function updateFlow(now) {
    if (!flowPoints || flowEdges.length === 0) return;
    const attr = flowPoints.geometry.attributes.position;
    const arr = attr.array;
    for (let i = 0; i < flowEdges.length; i++) {
        const e = flowEdges[i];
        // 三角波：0→1→0，光点往返而不是瞬移回起点
        const raw = (now * e.speed + e.phase) % 2;
        const t = raw <= 1 ? raw : 2 - raw;
        arr[i * 3] = e.ax + (e.bx - e.ax) * t;
        arr[i * 3 + 1] = e.ay + (e.by - e.ay) * t;
        arr[i * 3 + 2] = e.az + (e.bz - e.az) * t;
    }
    attr.needsUpdate = true;
}

/** 建立邻接表：悬停时点亮相关连线 */
function rebuildAdjacency(balls, pipes) {
    adjacency = new Map();
    for (const b of balls) adjacency.set(b.id, new Set());
    for (const p of pipes) {
        adjacency.get(p.a)?.add(p.b);
        adjacency.get(p.b)?.add(p.a);
    }
}

// ------------------------------------------------------------
// 选中
// ------------------------------------------------------------

/**
 * 高亮一次召回的球（多选）。
 *
 * 单选（点击）走 `selectBall`，会带脉冲与行星环；
 * 多选（召回结果）只需要光晕，不叠加复杂特效。
 *
 * @param {string[]} ids
 * @param {number} [durationMs] 自动清除的时长；0 表示一直保留
 */
export function highlightBalls(ids, durationMs = 0) {
    if (!scene || ids.length === 0) {
        return;
    }
    // 多选时只保留第一个的选中特效，其余仅提亮
    selectBall(ids[0]);
    if (durationMs > 0) {
        setTimeout(() => selectBall(null), durationMs);
    }
}

/**
 * 选中一颗球：脉冲外壳 + 行星环，其余球变暗。
 * @param {string | null} id
 */
export function selectBall(id) {
    if (!world) return;

    clearSelectFx();
    selectState.index = -1;
    selectState.ball = null;
    selectState.t = 0;

    if (!id) {
        restoreBallColors();
        return;
    }
    const idx = ballIndexById.get(id);
    if (idx == null) return;
    const b = lastBalls[idx];
    if (!b) return;

    const maxSize = Math.max(...lastBalls.map((x) => x.size_effective), 1e-6);
    const r = ballRadius(b.size_effective, maxSize);

    selectState.index = idx;
    selectState.ball = { x: b.x, y: b.y, z: b.z, size: r };

    // 其余球压暗，把视觉焦点收到选中的这颗上
    dimOtherBalls(idx);

    // 脉冲外壳
    const pulseGeom = new THREE.SphereGeometry(1, 16, 14);
    const pulseMat = new THREE.MeshBasicMaterial({
        color: 0xbfe4ff,
        transparent: true,
        opacity: 0.22,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
    });
    const pulse = new THREE.Mesh(pulseGeom, pulseMat);
    pulse.position.set(b.x, b.y, b.z);

    // 行星环：一个细圆环，倾斜一点，缓慢自转
    const ringGeom = new THREE.TorusGeometry(r * 2.6, r * 0.075, 8, 64);
    const ringMat = new THREE.MeshBasicMaterial({
        color: 0x9fd0ff,
        transparent: true,
        opacity: 0.55,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
    });
    const ring = new THREE.Mesh(ringGeom, ringMat);
    ring.position.set(b.x, b.y, b.z);
    ring.rotation.x = Math.PI / 2.6;

    selectFx = new THREE.Group();
    selectFx.add(pulse);
    selectFx.add(ring);
    selectFx.userData.pulse = pulse;
    selectFx.userData.ring = ring;
    world.add(selectFx);
}

/** 清除选中特效并恢复球色 */
export function clearHighlight() {
    clearSelectFx();
    selectState.index = -1;
    selectState.ball = null;
    restoreBallColors();
}

function clearSelectFx() {
    if (selectFx) {
        if (world) world.remove(selectFx);
        selectFx.traverse((o) => {
            if (o.geometry) o.geometry.dispose();
            if (o.material) o.material.dispose();
        });
        selectFx = null;
    }
}

/** 选中特效动画：脉冲呼吸 + 光环自转 */
function updateSelectFx(now) {
    if (!selectFx || !selectState.ball) return;
    selectState.t = Math.min(1, selectState.t + 0.04);

    const { size } = selectState.ball;
    const pulse = selectFx.userData.pulse;
    const ring = selectFx.userData.ring;

    // 入场放大 + 之后持续呼吸
    const breathe = 1 + Math.sin(now * 0.0022) * 0.12;
    const k = (1.15 + 0.35 * selectState.t) * breathe;
    pulse.scale.setScalar(size * k);
    pulse.material.opacity = 0.10 + 0.16 * (0.5 + 0.5 * Math.sin(now * 0.0022));

    ring.rotation.z = now * 0.0009;
    ring.scale.setScalar(1 + Math.sin(now * 0.0016) * 0.05);
}

/** 未选中的球压暗 */
function dimOtherBalls(keepIdx) {
    if (!ballMesh || ballBaseColors.length === 0) return;
    const c = new THREE.Color();
    for (let i = 0; i < ballBaseColors.length; i++) {
        const base = ballBaseColors[i];
        if (i === keepIdx) {
            c.copy(base).multiplyScalar(1.6);
            c.r = Math.min(c.r, 1);
            c.g = Math.min(c.g, 1);
            c.b = Math.min(c.b, 1);
        } else {
            c.copy(base).multiplyScalar(0.35);
        }
        ballMesh.setColorAt(i, c);
    }
    if (ballMesh.instanceColor) ballMesh.instanceColor.needsUpdate = true;
}

function restoreBallColors() {
    if (!ballMesh || ballBaseColors.length === 0) return;
    for (let i = 0; i < ballBaseColors.length; i++) {
        ballMesh.setColorAt(i, ballBaseColors[i]);
    }
    if (ballMesh.instanceColor) ballMesh.instanceColor.needsUpdate = true;
}

// ------------------------------------------------------------
// 释放
// ------------------------------------------------------------

/** 释放所有 GPU 资源 */
export function disposeScene() {
    if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
    }
    clearSelectFx();
    lastBalls = [];
    ballBaseColors = [];
    ballIndexById = new Map();
    adjacency = new Map();
    flowEdges = [];

    if (ballMesh) {
        ballMesh.geometry.dispose();
        ballMesh.material.dispose();
        ballMesh = null;
    }
    if (shellMesh) {
        shellMesh.geometry.dispose();
        shellMesh.material.dispose();
        shellMesh = null;
    }
    if (glowPoints) {
        glowPoints.geometry.dispose();
        glowPoints.material.dispose();
        glowPoints = null;
    }
    if (pipeLines) {
        pipeLines.geometry.dispose();
        pipeLines.material.dispose();
        pipeLines = null;
    }
    if (flowPoints) {
        flowPoints.geometry.dispose();
        flowPoints.material.dispose();
        flowPoints = null;
    }
    if (starField) {
        starField.geometry.dispose();
        starField.material.dispose();
        starField = null;
    }
    if (nebula) {
        nebula.geometry.dispose();
        nebula.material.map?.dispose();
        nebula.material.dispose();
        nebula = null;
    }
    if (scene && scene.background && scene.background.isTexture) {
        scene.background.dispose();
    }
    if (renderer) {
        renderer.dispose();
        renderer = null;
    }
    world = null;
    scene = null;
    camera = null;
}

function disposeBalls() {
    if (ballMesh) {
        world?.remove(ballMesh);
        ballMesh.geometry.dispose();
        ballMesh.material.dispose();
        ballMesh = null;
    }
    if (shellMesh) {
        world?.remove(shellMesh);
        shellMesh.geometry.dispose();
        shellMesh.material.dispose();
        shellMesh = null;
    }
    if (glowPoints) {
        world?.remove(glowPoints);
        glowPoints.geometry.dispose();
        glowPoints.material.dispose();
        glowPoints = null;
    }
}

// ------------------------------------------------------------
// 拾取与交互
// ------------------------------------------------------------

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
 * 「页面全黑」这类问题从外部只能靠截图看，而截图看不出到底是
 * 「没数据」「没画」「画到相机背后」哪一种。把内部计数暴露出来，
 * 就能用一行 JSON 区分。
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
        shellCount: shellMesh ? shellMesh.count : -1,
        glowCount: glowPoints ? glowPoints.geometry.attributes.position.count : -1,
        starCount: starField ? starField.geometry.attributes.position.count : -1,
        flowCount: flowPoints ? flowPoints.geometry.attributes.position.count : -1,
        pipeSegments: pipeLines
            ? pipeLines.geometry.attributes.position.count / 2
            : -1,
        selected: selectState.index,
        hovered: hoveredId,
        canvas: renderer
            ? [renderer.domElement.clientWidth, renderer.domElement.clientHeight]
            : null,
    };
}

window.__sceneDiag = sceneDiag;
// 选中入口也暴露出来：CDP 探针要能验证脉冲/行星环不报错，
// 又不想为了「点中某颗球」去反算屏幕坐标
window.__sceneSelect = selectBall;
window.__sceneDebug = () => ({
    world: !!world,
    ballIds: ballIds.length,
    indexMap: ballIndexById.size,
    lastBalls: lastBalls.length,
    baseColors: ballBaseColors.length,
    sample: ballIds.slice(0, 3),
});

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

    // 所有点精灵的像素换算都依赖视口高度，窗口一变就得跟着改
    const scale = pixelScale(h);
    for (const pts of [glowPoints, flowPoints, starField]) {
        if (pts && pts.material.uniforms?.uPixelScale) {
            pts.material.uniforms.uPixelScale.value = scale;
        }
    }
}

// ------------------------------------------------------------
// 内部：颜色与几何
// ------------------------------------------------------------

function currentHeight() {
    return renderer?.domElement.clientHeight || 900;
}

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
 * 球颜色：状态基色 × 亮度
 *
 * 亮度由两部分组成——本身有多强（size_effective 归一化）与被打亮过多少次
 * （lit_count）。两者都用压缩函数（sqrt / log1p），否则少数大球会把
 * 其余全部压成灰点。
 *
 * 下限 0.35 是刻意留的：休眠球也要能看见，不能变成黑洞。
 */
function ballColor(b, maxSize, out) {
    const tint = STATUS_TINT[b.status] ?? STATUS_TINT.active;
    const strength = Math.sqrt(b.size_effective / maxSize);
    const litBoost = Math.min(1 + Math.log1p(b.lit_count) * 0.2, 1.6);
    const k = Math.min(0.35 + 0.65 * strength, 1.0) * litBoost;
    out.setRGB(
        Math.min(tint[0] * k, 1),
        Math.min(tint[1] * k, 1),
        Math.min(tint[2] * k, 1)
    );
    return out;
}

/** 深空背景：蓝紫径向渐变 */
function makeBackgroundTexture() {
    const size = 512;
    const c = document.createElement('canvas');
    c.width = c.height = size;
    const ctx = c.getContext('2d');
    const g = ctx.createRadialGradient(
        size / 2,
        size * 0.45,
        0,
        size / 2,
        size / 2,
        size * 0.78
    );
    // 中心深空蓝 → 外圈沉入带紫的近黑
    g.addColorStop(0, '#161f38');
    g.addColorStop(0.35, '#0e1526');
    g.addColorStop(0.7, '#090b16');
    g.addColorStop(1, '#05040b');
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, size, size);

    const tex = new THREE.CanvasTexture(c);
    tex.colorSpace = THREE.SRGBColorSpace;
    return tex;
}

/**
 * 星云：几个大尺寸柔光斑叠加
 *
 * 用一个 plane + canvas 纹理而不是真 3D 体积：星云的视觉本质是
 * 「几团很淡的有色光」，用贴图足够，而且只要 1 个 draw call。
 */
function makeNebula() {
    const size = 1024;
    const c = document.createElement('canvas');
    c.width = c.height = size;
    const ctx = c.getContext('2d');

    const blob = (cx, cy, r, rgb, alpha) => {
        const g = ctx.createRadialGradient(cx, cy, 0, cx, cy, r);
        g.addColorStop(0, `rgba(${rgb},${alpha})`);
        g.addColorStop(0.45, `rgba(${rgb},${alpha * 0.42})`);
        g.addColorStop(1, `rgba(${rgb},0)`);
        ctx.fillStyle = g;
        ctx.beginPath();
        ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.fill();
    };

    // 暗青与暗紫交叠，制造冷暖对冲的「星云感」
    blob(size * 0.36, size * 0.42, size * 0.34, '38,96,148', 0.16);
    blob(size * 0.66, size * 0.58, size * 0.30, '96,52,138', 0.14);
    blob(size * 0.52, size * 0.30, size * 0.22, '30,72,120', 0.12);
    blob(size * 0.44, size * 0.70, size * 0.20, '70,40,110', 0.10);

    const tex = new THREE.CanvasTexture(c);
    tex.colorSpace = THREE.SRGBColorSpace;

    const geom = new THREE.PlaneGeometry(26, 26);
    const mat = new THREE.MeshBasicMaterial({
        map: tex,
        transparent: true,
        opacity: 0.85,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
        depthTest: false,
    });
    const mesh = new THREE.Mesh(geom, mat);
    mesh.position.z = -12;
    mesh.renderOrder = -1;
    return mesh;
}

/**
 * 星空：三层景深
 *
 * 远景成簇、极小极暗；中景中等；近景稀疏但带十字星芒。
 * 三层合并成一个 Points（用 aSize/aSpike 区分），只占 1 个 draw call。
 */
function makeStarField() {
    const LAYERS = [
        { count: 3000, size: [0.020, 0.045], bright: [0.08, 0.30], r: [60, 130], spike: 0 },
        { count: 800, size: [0.055, 0.11], bright: [0.30, 0.62], r: [30, 70], spike: 0 },
        { count: 180, size: [0.16, 0.30], bright: [0.62, 1.0], r: [14, 34], spike: 1 },
    ];

    const total = LAYERS.reduce((s, l) => s + l.count, 0);
    const pos = new Float32Array(total * 3);
    const size = new Float32Array(total);
    const col = new Float32Array(total * 3);
    const spike = new Float32Array(total);

    let i = 0;
    for (const L of LAYERS) {
        for (let k = 0; k < L.count; k++, i++) {
            const r = L.r[0] + Math.random() * (L.r[1] - L.r[0]);
            // 球面均匀采样
            const u = Math.random() * 2 - 1;
            const phi = Math.acos(u);
            const theta = Math.random() * Math.PI * 2;
            pos[i * 3] = r * Math.sin(phi) * Math.cos(theta);
            pos[i * 3 + 1] = r * Math.cos(phi);
            pos[i * 3 + 2] = r * Math.sin(phi) * Math.sin(theta);

            size[i] = L.size[0] + Math.random() * (L.size[1] - L.size[0]);

            // 亮度幂分布：多数很暗、少数很亮，才有疏密
            const b =
                L.bright[0] +
                Math.pow(Math.random(), 2.2) * (L.bright[1] - L.bright[0]);
            // 冷白偏一点点蓝，避免纯白显得脏
            col[i * 3] = b * 0.90;
            col[i * 3 + 1] = b * 0.95;
            col[i * 3 + 2] = b;
            spike[i] = L.spike;
        }
    }

    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.BufferAttribute(pos, 3));
    geom.setAttribute('aSize', new THREE.BufferAttribute(size, 1));
    geom.setAttribute('aColor', new THREE.BufferAttribute(col, 3));
    geom.setAttribute('aSpike', new THREE.BufferAttribute(spike, 1));

    return new THREE.Points(geom, makePointMaterial());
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
        if (orbit.dragging) {
            const dx = e.clientX - orbit.lastX;
            const dy = e.clientY - orbit.lastY;
            orbit.lastX = e.clientX;
            orbit.lastY = e.clientY;
            orbit.theta -= dx * 0.006;
            orbit.phi = Math.max(
                0.15,
                Math.min(Math.PI - 0.15, orbit.phi - dy * 0.006)
            );
            updateCamera();
            postponeAutoRotate();
            return;
        }

        // 悬停：节流 100ms。InstancedMesh 的 raycast 是 O(n)，
        // 5000 球时每帧都做会吃掉主线程。
        const now = performance.now();
        if (now - lastHoverAt < 100) return;
        lastHoverAt = now;
        const id = pickAt(canvas, e.clientX, e.clientY);
        if (id !== hoveredId) {
            hoveredId = id;
            canvas.style.cursor = id ? 'pointer' : 'default';
        }
    });

    canvas.addEventListener('pointerup', (e) => {
        orbit.dragging = false;
        canvas.releasePointerCapture(e.pointerId);
        postponeAutoRotate();
        // 位移小于阈值视为点击而非拖拽：拖拽旋转时不该触发选中
        const moved = Math.hypot(e.clientX - downPos.x, e.clientY - downPos.y);
        if (moved < 4) {
            const id = pickAt(canvas, e.clientX, e.clientY);
            if (id && pickCallback) pickCallback(id);
        }
    });

    canvas.addEventListener(
        'wheel',
        (e) => {
            e.preventDefault();
            orbit.radius = Math.max(
                1.2,
                Math.min(9, orbit.radius + e.deltaY * 0.0015)
            );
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
 *
 * @returns {string | null}
 */
function pickAt(canvas, clientX, clientY) {
    if (!ballMesh || !camera || !renderer) return null;

    const rect = canvas.getBoundingClientRect();
    const ndc = new THREE.Vector2(
        ((clientX - rect.left) / rect.width) * 2 - 1,
        -((clientY - rect.top) / rect.height) * 2 + 1
    );
    const ray = new THREE.Raycaster();
    ray.setFromCamera(ndc, camera);

    const hits = ray.intersectObject(ballMesh, false);
    if (hits.length === 0) return null;

    const idx = hits[0].instanceId;
    if (idx == null) return null;
    return ballIds[idx] ?? null;
}
