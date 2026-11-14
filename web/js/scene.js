// @ts-check
// 大禹水利记忆网络 · Three.js 场景 ——「深空星图」
//
// 与 Rust 的分工：Rust 只负责「数据是什么」，本文件负责「怎么画」。
// 所有几何、材质、后处理都在这里，Rust 侧只传数组。
//
// 视觉基调：不是「黑底 + 白点」，而是有厚度、有层次、会呼吸的深空。
//
//   · 后处理  自写 Bloom 管线（亮部提取 → 双向高斯 → 合成），这是「不干瘪」的关键
//   · 背景    深蓝紫渐变 + 星云 + 三层景深星点（近景带十字星芒）+ 极慢漂移
//   · 节点    白色小核心 + 大尺寸渐变光晕（additive），亮度表达强度而非色相
//   · 连线    1px 极细半透明暗青，中间亮两端透明，配 2-4px 发光流光与拖尾
//   · 选中    放大 1.2 倍 + 呼吸光环（20%~80%，2 秒周期），无关节点降到 25%
//
// 为什么自写 Bloom：项目只带 `three.module.js` 单文件，没有 addons，
// `EffectComposer` / `UnrealBloomPass` 都不可用。整个管线只需 3 个 shader，
// 而且比 UnrealBloomPass 少一半 pass——对 5000 球场景反而更快。

import * as THREE from 'three';
import { jitterBalls, ballRadius, pixelScale } from '/js/pure.js';
import { disposeMaterial, disposeObject } from '/js/dispose.js';

// ------------------------------------------------------------
// 模块状态
// ------------------------------------------------------------

/** @type {THREE.WebGLRenderer | null} */
let renderer = null;
/** @type {THREE.Scene | null} */
let scene = null;
/** @type {THREE.PerspectiveCamera | null} */
let camera = null;
/** 球与连线的父容器：整体漂浮靠它 */
let world = null;
/** @type {THREE.InstancedMesh | null} 球内核 */
let ballMesh = null;
/** @type {THREE.Points | null} 球的光晕 */
let glowPoints = null;
/** @type {THREE.LineSegments | null} 连线 */
let pipeLines = null;
/** @type {THREE.Points | null} 连线上的流光（含拖尾） */
let flowPoints = null;
/** @type {THREE.Points | null} 星点（三层合一） */
let starField = null;
/** @type {THREE.Mesh | null} 深空底色（跟随相机） */
let backdrop = null;
/** @type {THREE.Group | null} 二十八宿星图 */
let mansions = null;
/** @type {THREE.Group | null} 天球随机星云（装饰） */
let skyNebulae = null;
/** @type {THREE.Group | null} 选中特效组 */
let selectFx = null;
/** Bloom 管线 */
let bloom = null;

/** 每颗球的基准 alpha（选中聚焦时用来恢复） */
let glowBaseAlpha = new Float32Array(0);

/** 上一帧的球数据 */
let lastBalls = [];
/** 上一帧的边数据，选中时用来单独点亮 */
let lastPipes = [];
/** 选中球的高亮连线（叠加在全局线上） */
let highlightLines = null;
/** 每颗球的原始颜色，选中变暗时用来恢复 */
let ballBaseColors = [];
/** 球 id → 下标 */
let ballIndexById = new Map();
/** 球 id → 邻接球 id 集合 */
let adjacency = new Map();
/** 每条边的几何与相位，updateFlow 用 */
let flowEdges = [];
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

// 自动旋转
const autoRotate = {
    enabled: true,
    resumeAt: 0,
    speed: 0.0012,
    delayMs: 2500,
};

// 选中特效动画状态
const selectState = {
    index: -1,
    /** @type {{x:number,y:number,z:number,size:number}|null} */
    ball: null,
    t: 0,
};

// ------------------------------------------------------------
// 视觉常量（想调观感改这里）
// ------------------------------------------------------------

/** Bloom 参数：强度 / 阈值 / 模糊半径倍数 */
const BLOOM = {
    // 阈值从 0.38 提到 0.58：低阈值会把大片暗部一起抬起来，
    // 5000 球时就是「全屏泛白」。只有真正亮的点才该泛光。
    strength: 1.15,
    threshold: 0.55,
    radius: 1.15,
};

/** 球的状态 → 基色 */
// HDR 值（>1）。原因：加法混合下最终亮度 = alpha × RGB，
// alpha 只有 0.6~0.85 时，纯白 1.0 乘完就只剩 0.6~0.85，
// 再叠到深色背景上就是灰白。必须让 alpha × RGB 超过 1，
// 过曝成真正的白。RT 是 HalfFloat，支持 >1 的值。
const STATUS_TINT = {
    active: [2.00, 2.00, 2.00],    // 纯白
    archived: [1.55, 1.70, 2.00],  // 冷白偏蓝
    contested: [2.00, 1.80, 1.30], // 暖白
    deleted: [1.90, 1.55, 1.65],   // 淡粉白
};

/** 未点亮、低权重的球：半透明暗青，几乎融入背景 */
// 休眠球同样是 HDR 白：亮度靠 alpha 降，颜色本身不压暗
const COLOR_DORMANT = new THREE.Color(1.55, 1.62, 1.78);

/** 未点亮球的透明度 */
const DORMANT_ALPHA = 0.72;

/** 节点屏幕直径硬上限（px）——不加限制就会出现巨大灰斑块 */
const MAX_POINT_PX = 24;

/**
 * 雾效：指数衰减（等价 `FogExp2`）
 *
 * 线性 smoothstep 的过渡是均匀的，看起来像「一层灰纱」；指数衰减
 * 近处几乎不变、远处急剧消失，这才是大气/深空的真实观感。
 * 密度相对相机距离归一化，缩放时始终包住球壳（半径约 1）。
 */
const FOG = { densityScale: 1.2 };

/** 连线基色：暗青，默认几乎隐形 */
const COLOR_PIPE = new THREE.Color(0x1a365d);
/** 流光颜色 */
const COLOR_FLOW = new THREE.Color(0x00e5ff);

/** 每条边拆成几段来画渐变 */
const PIPE_SEGMENTS = 6;
/** 流光拖尾点数（含头） */
const FLOW_TRAIL = 4;

// ------------------------------------------------------------
// Shader：通用发光点
// ------------------------------------------------------------

const POINT_VERT = `
attribute float aSize;
attribute vec3 aColor;
attribute float aSpike;
attribute float aAlpha;
varying vec3 vColor;
varying float vSpike;
varying float vAlpha;
varying float vFog;
uniform float uPixelScale;
uniform float uMaxPixel;
uniform float uFogDensity;
void main() {
    vColor = aColor;
    vSpike = aSpike;
    vAlpha = aAlpha;
    vec4 mv = modelViewMatrix * vec4(position, 1.0);
    // 世界单位 → 像素：大球光晕大、小球光晕小，且随距离自动缩放。
    // uMaxPixel 是硬上限——没有它，相机拉近时高权重球会糊成巨大的灰斑。
    float px = aSize * uPixelScale / max(-mv.z, 0.001);
    gl_PointSize = min(px, uMaxPixel);

    // 雾效：远处的点隐入背景，旋转时才能看出体积。
    // ShaderMaterial 不认 scene.fog，只能自己算。
    float dist = -mv.z;
    vFog = uFogDensity > 0.0
        ? 1.0 - exp(-uFogDensity * dist * dist)
        : 0.0;

    gl_Position = projectionMatrix * mv;
}
`;

const POINT_FRAG = `
varying vec3 vColor;
varying float vSpike;
varying float vAlpha;
varying float vFog;
void main() {
    vec2 p = gl_PointCoord - 0.5;
    float d = length(p);
    if (d > 0.5) discard;

    // 核心集中、边缘柔和——没有 pow 这一步就是均匀圆盘。
    // 指数 1.7 而非 2.2：2.2 在 2-4px 的小点上几乎看不出羽化，
    // 看起来就是「硬邦邦的白像素」，像屏幕上的灰尘。
    float core = pow(smoothstep(0.5, 0.0, d), 1.7);

    float spike = 0.0;
    if (vSpike > 0.5) {
        // 相机衍射的十字形态：两个轴向拉伸的高斯叠加
        float hx = exp(-abs(p.y) * 42.0) * exp(-abs(p.x) * 5.0);
        float vy = exp(-abs(p.x) * 42.0) * exp(-abs(p.y) * 5.0);
        spike = max(hx, vy) * 0.85;
    }

    float a = clamp(core + spike, 0.0, 1.0) * vAlpha * (1.0 - vFog);
    // 远处不只变透明，颜色也压暗——否则叠加混合下远处仍是亮的
    vec3 c = vColor * (1.0 - vFog * 0.85);
    gl_FragColor = vec4(c * a, a);
}
`;

/**
 * 点材质
 *
 * @param {number} maxPixel 屏幕直径硬上限（px）
 * @param {boolean} fogged  是否参与雾效（星点/星云不参与，它们在全吞范围内）
 */
function makePointMaterial(maxPixel = MAX_POINT_PX, fogged = true) {
    return new THREE.ShaderMaterial({
        vertexShader: POINT_VERT,
        fragmentShader: POINT_FRAG,
        uniforms: {
            uPixelScale: { value: pixelScale(currentHeight()) },
            uMaxPixel: { value: maxPixel },
            uFogDensity: { value: fogged ? 0.1 : 0.0 },
        },
        transparent: true,
        // depthTest 关掉：加法混合下粒子互相覆盖时不写深度，
        // 开着会在密集区边缘留下暗边
        depthTest: false,
        depthWrite: false,
        blending: THREE.AdditiveBlending,
    });
}

// ------------------------------------------------------------
// Shader：Bloom 三段
// ------------------------------------------------------------

const FS_VERT = `
varying vec2 vUv;
void main() {
    vUv = uv;
    gl_Position = vec4(position.xy, 0.0, 1.0);
}
`;

/** 亮部提取：只让超过阈值的部分参与发光，背景暗部不发散 */
const BRIGHT_FRAG = `
uniform sampler2D tDiffuse;
uniform float uThreshold;
varying vec2 vUv;
void main() {
    vec3 c = texture2D(tDiffuse, vUv).rgb;
    float l = dot(c, vec3(0.2126, 0.7152, 0.0722));
    // smoothstep 而不是 step：硬切会在阈值边界留下可见的环
    float k = smoothstep(uThreshold, uThreshold + 0.18, l);
    gl_FragColor = vec4(c * k, 1.0);
}
`;

/** 9-tap 高斯，水平与垂直各跑一次（分离式卷积） */
const BLUR_FRAG = `
uniform sampler2D tDiffuse;
uniform vec2 uTexel;
uniform vec2 uDirection;
varying vec2 vUv;
void main() {
    vec2 step = uTexel * uDirection;
    vec3 sum = texture2D(tDiffuse, vUv).rgb * 0.227;
    sum += (texture2D(tDiffuse, vUv + step).rgb
          + texture2D(tDiffuse, vUv - step).rgb) * 0.194;
    sum += (texture2D(tDiffuse, vUv + step * 2.0).rgb
          + texture2D(tDiffuse, vUv - step * 2.0).rgb) * 0.121;
    sum += (texture2D(tDiffuse, vUv + step * 3.0).rgb
          + texture2D(tDiffuse, vUv - step * 3.0).rgb) * 0.054;
    sum += (texture2D(tDiffuse, vUv + step * 4.0).rgb
          + texture2D(tDiffuse, vUv - step * 4.0).rgb) * 0.016;
    gl_FragColor = vec4(sum, 1.0);
}
`;

/** 合成：原图 + 泛光，最后做 linear→sRGB（ShaderMaterial 不自动转） */
const COMPOSITE_FRAG = `
uniform sampler2D tScene;
uniform sampler2D tBloom;
uniform float uStrength;
uniform float uVignette;
varying vec2 vUv;
void main() {
    vec3 base = texture2D(tScene, vUv).rgb;
    vec3 glow = texture2D(tBloom, vUv).rgb;
    vec3 c = base + glow * uStrength;

    // 暗角：边缘压暗，视线自然收向中心。
    // 电影感的一大半来自这个，成本却只有一行。
    vec2 p = (vUv - 0.5) * 2.0;
    float vig = smoothstep(1.55, 0.35, length(p) * 1.25);
    c *= mix(1.0, vig, uVignette);

    gl_FragColor = vec4(pow(clamp(c, 0.0, 1.0), vec3(1.0 / 2.2)), 1.0);
}
`;

/**
 * 搭一条最小 Bloom 管线
 *
 *   scene → rtScene（全分辨率）
 *   rtScene → 亮部提取 → rtBright（半分辨率）
 *   rtBright → 模糊H → rtBlurA → 模糊V → rtBlurB
 *   rtScene + rtBlurB × strength → canvas
 *
 * 半分辨率是刻意的：泛光本来就是低频信息，全分辨率做只是浪费填充率。
 */
function makeBloom(w, h) {
    const hw = Math.max(1, Math.floor(w / 2));
    const hh = Math.max(1, Math.floor(h / 2));

    const rtOpts = {
        type: THREE.HalfFloatType,
        minFilter: THREE.LinearFilter,
        magFilter: THREE.LinearFilter,
        depthBuffer: true,
        stencilBuffer: false,
    };
    const rtScene = new THREE.WebGLRenderTarget(w, h, rtOpts);
    // 模糊链不需要深度
    const blurOpts = { ...rtOpts, depthBuffer: false };
    const rtBright = new THREE.WebGLRenderTarget(hw, hh, blurOpts);
    const rtBlurA = new THREE.WebGLRenderTarget(hw, hh, blurOpts);
    const rtBlurB = new THREE.WebGLRenderTarget(hw, hh, blurOpts);

    const brightMat = new THREE.ShaderMaterial({
        vertexShader: FS_VERT,
        fragmentShader: BRIGHT_FRAG,
        uniforms: {
            tDiffuse: { value: null },
            uThreshold: { value: BLOOM.threshold },
        },
        depthTest: false,
        depthWrite: false,
    });

    const blurMat = new THREE.ShaderMaterial({
        vertexShader: FS_VERT,
        fragmentShader: BLUR_FRAG,
        uniforms: {
            tDiffuse: { value: null },
            uTexel: { value: new THREE.Vector2(1 / hw, 1 / hh) },
            uDirection: { value: new THREE.Vector2(1, 0) },
        },
        depthTest: false,
        depthWrite: false,
    });

    const compMat = new THREE.ShaderMaterial({
        vertexShader: FS_VERT,
        fragmentShader: COMPOSITE_FRAG,
        uniforms: {
            tScene: { value: null },
            tBloom: { value: null },
            uStrength: { value: BLOOM.strength },
            uVignette: { value: 0.72 },
        },
        depthTest: false,
        depthWrite: false,
    });

    return {
        rtScene,
        rtBright,
        rtBlurA,
        rtBlurB,
        brightMat,
        blurMat,
        compMat,
        width: w,
        height: h,
    };
}

/** 全屏四边形，blit 用 */
const fsScene = new THREE.Scene();
const fsCam = new THREE.OrthographicCamera(-1, 1, 1, -1, 0, 1);
const fsQuad = new THREE.Mesh(new THREE.PlaneGeometry(2, 2));
fsQuad.frustumCulled = false;
fsScene.add(fsQuad);

function blit(material, target) {
    if (!renderer) return;
    fsQuad.material = material;
    renderer.setRenderTarget(target);
    renderer.clear();
    renderer.render(fsScene, fsCam);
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
    // 不开 toneMapping：整条管线的亮度控制在 Bloom 里做，
    // 两层色调映射叠在一起会让亮部失去层次。
    renderer.toneMapping = THREE.NoToneMapping;

    scene = new THREE.Scene();
    // 不用 scene.background：底色 quad 每帧贴在相机前方铺满视野，
    // 背景层永远看不到，留着只是多一次全屏绘制。
    // 内置材质（球、线）靠 scene.fog 生效；自写 shader 自己算（见 POINT_VERT）
    scene.fog = new THREE.Fog(0x0a0e1c, 2.4, 5.6);

    camera = new THREE.PerspectiveCamera(50, 1, 0.01, 400);
    updateCamera();

    world = new THREE.Group();
    scene.add(world);

    backdrop = makeBackdrop();
    scene.add(backdrop);

    starField = makeStarField();
    scene.add(starField);

    mansions = makeMansions();
    scene.add(mansions);

    skyNebulae = makeSkyNebulae();
    scene.add(skyNebulae);

    bindInteraction(canvas);
    resize(canvas);

    const loop = () => {
        rafId = requestAnimationFrame(loop);
        if (!renderer || !scene || !camera) return;
        const now = performance.now();

        // 自动旋转
        if (autoRotate.enabled && !orbit.dragging && now >= autoRotate.resumeAt) {
            orbit.theta += autoRotate.speed;
            updateCamera();
        }

        // 整体极慢漂浮 + 呼吸缩放（像一团活着的星系）
        if (world) {
            world.position.y = Math.sin(now * 0.00021) * 0.045;
            world.position.x = Math.sin(now * 0.00017 + 1.7) * 0.035;
            world.rotation.z = Math.sin(now * 0.00013) * 0.012;
            world.scale.setScalar(1 + Math.sin(now * 0.00037) * 0.006);
        }

        // 底色贴在相机前方，永远铺满
        updateBackdrop();

        // 星点极慢漂移，制造「宇宙的静止感」
        if (starField) {
            starField.rotation.y = now * 0.0000042;
            starField.rotation.x = Math.sin(now * 0.000011) * 0.03;
        }

        updateFlow(now);
        updateSelectFx(now);

        renderFrame();
    };
    loop();
}

/** 一帧的完整渲染：场景 → 亮部 → 模糊 → 合成 */
function renderFrame() {
    if (!renderer || !scene || !camera) return;

    if (!bloom) {
        renderer.setRenderTarget(null);
        renderer.render(scene, camera);
        return;
    }

    // 1. 场景到离屏
    renderer.setRenderTarget(bloom.rtScene);
    renderer.clear();
    renderer.render(scene, camera);

    // 2. 亮部提取
    bloom.brightMat.uniforms.tDiffuse.value = bloom.rtScene.texture;
    blit(bloom.brightMat, bloom.rtBright);

    // 3. 水平模糊
    bloom.blurMat.uniforms.tDiffuse.value = bloom.rtBright.texture;
    bloom.blurMat.uniforms.uDirection.value.set(BLOOM.radius, 0);
    blit(bloom.blurMat, bloom.rtBlurA);

    // 4. 垂直模糊
    bloom.blurMat.uniforms.tDiffuse.value = bloom.rtBlurA.texture;
    bloom.blurMat.uniforms.uDirection.value.set(0, BLOOM.radius);
    blit(bloom.blurMat, bloom.rtBlurB);

    // 5. 合成到屏幕
    bloom.compMat.uniforms.tScene.value = bloom.rtScene.texture;
    bloom.compMat.uniforms.tBloom.value = bloom.rtBlurB.texture;
    blit(bloom.compMat, null);
}

/**
 * 重建球与连线。
 * @param {Array<{id:string,x:number,y:number,z:number,size:number,size_effective:number,lit_count:number,status:string}>} balls
 * @param {Array<{a:string,b:string,w:number}>} pipes
 */
export function setGraph(balls, pipes) {
    if (!scene || !world) return;

    // 只画 size 最大的 2/3。
    // 力导向的球体体积固定，节点数直接决定「间距」——少画 1/3 最暗的球，
    // 剩下的间距就拉开了。被跳过的都是 lit_count=0 的休眠球，
    // 它们本来就几乎看不见，去掉只是减噪，不丢信息。
    const keep = Math.ceil(balls.length * (2 / 3));
    const visible = [...balls]
        .sort((a, b) => b.size_effective - a.size_effective)
        .slice(0, keep);

    // 先打散再画：力导向给出的是近乎完美的球壳，直接渲染就是「荔枝」。
    // 扰动只作用于渲染坐标，数据本身不变。
    lastBalls = jitterBalls(visible);
    lastPipes = pipes;

    const maxSize = Math.max(...lastBalls.map((b) => b.size_effective), 1e-6);
    buildBalls(lastBalls, maxSize);
    buildPipes(lastBalls, pipes, maxSize);
    rebuildAdjacency(lastBalls, pipes);

    selectState.index = -1;
    selectState.ball = null;
    clearSelectFx();
    hoveredId = null;
}

/** 球：内核 + 光晕（外壳取消，羽化靠 shader） */
function buildBalls(balls, maxSize) {
    disposeBalls();
    ballBaseColors = [];

    if (balls.length === 0) {
        ballIds = [];
        ballIndexById = new Map();
        return;
    }

    // 最亮的 N 个给十字星芒——星云里只有「超新星」配得上这个特效
    const ranked = [...balls].sort((a, b) => b.size_effective - a.size_effective);
    const spikeIds = new Set(ranked.slice(0, 20).map((b) => b.id));

    // 10×8 段：5000 球时每个球只占 2-4px，再细分只是浪费顶点
    const geom = new THREE.SphereGeometry(1, 10, 8);
    // 球体**不可见**，只当拾取体用。
    // 之前用可见实心球 + MeshBasicMaterial，放大后就是一块没有边缘羽化的硬圆——
    // 这就是图里那些「巨大灰斑块」。真正的视觉全交给下面的 Points 光晕。
    const coreMat = new THREE.MeshBasicMaterial({
        colorWrite: false,
        depthWrite: false,
    });
    ballMesh = new THREE.InstancedMesh(geom, coreMat, balls.length);
    ballMesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);

    const m = new THREE.Matrix4();
    const color = new THREE.Color();

    const n = balls.length;
    const glowPos = new Float32Array(n * 3);
    const glowSize = new Float32Array(n);
    const glowCol = new Float32Array(n * 3);
    const glowSpike = new Float32Array(n);
    const glowAlpha = new Float32Array(n);

    const logMax = Math.log1p(maxSize) || 1;

    balls.forEach((b, i) => {
        const r = ballRadius(b.size_effective, logMax);

        // 拾取体比视觉半径大 2 倍：点太小根本点不中
        const pick = r * 2;
        m.makeScale(pick, pick, pick);
        m.setPosition(b.x, b.y, b.z);
        ballMesh.setMatrixAt(i, m);

        const c = ballColor(b, maxSize, color);
        ballBaseColors.push(c.clone());

        glowPos[i * 3] = b.x;
        glowPos[i * 3 + 1] = b.y;
        glowPos[i * 3 + 2] = b.z;
        // 光晕比本体大 2.2 倍：之前 4 倍 + 无像素上限 = 灰斑块
        glowSize[i] = r * 2.2;

        // 休眠球：暗青 + 40% 透明，几乎看不见；点亮的球才有颜色
        const lit = b.lit_count > 0 || b.size_effective > maxSize * 0.3;
        if (lit) {
            // 不截断：HDR 值要保留，加法混合后才会过曝成白
            glowCol[i * 3] = c.r * 1.25;
            glowCol[i * 3 + 1] = c.g * 1.25;
            glowCol[i * 3 + 2] = c.b * 1.25;
            glowAlpha[i] = 0.85;
        } else {
            glowCol[i * 3] = c.r;
            glowCol[i * 3 + 1] = c.g;
            glowCol[i * 3 + 2] = c.b;
            glowAlpha[i] = DORMANT_ALPHA;
        }
        glowSpike[i] = spikeIds.has(b.id) ? 1 : 0;
    });

    ballMesh.instanceMatrix.needsUpdate = true;
    world.add(ballMesh);

    const gGeom = new THREE.BufferGeometry();
    gGeom.setAttribute('position', new THREE.BufferAttribute(glowPos, 3));
    gGeom.setAttribute('aSize', new THREE.BufferAttribute(glowSize, 1));
    gGeom.setAttribute('aColor', new THREE.BufferAttribute(glowCol, 3));
    gGeom.setAttribute('aSpike', new THREE.BufferAttribute(glowSpike, 1));
    gGeom.setAttribute('aAlpha', new THREE.BufferAttribute(glowAlpha, 1));
    glowPoints = new THREE.Points(gGeom, makePointMaterial(MAX_POINT_PX));
    world.add(glowPoints);
    glowBaseAlpha = Float32Array.from(glowAlpha);

    ballIds = balls.map((b) => b.id);
    ballIndexById = new Map(ballIds.map((id, i) => [id, i]));
}

/** 连线：极细渐变 + 流光带拖尾 */
function buildPipes(balls, pipes, maxSize) {
    if (pipeLines) {
        world.remove(pipeLines);
        pipeLines.geometry.dispose();
        disposeMaterial(pipeLines.material);
        pipeLines = null;
    }
    if (flowPoints) {
        world.remove(flowPoints);
        flowPoints.geometry.dispose();
        disposeMaterial(flowPoints.material);
        flowPoints = null;
    }
    flowEdges = [];

    if (pipes.length === 0 || balls.length === 0) return;

    const byId = new Map(balls.map((b) => [b.id, b]));
    const pos = [];
    const col = [];
    /** 全部边先收集，最后再筛出最强的几条做流光 */
    const allEdges = [];

    for (const p of pipes) {
        const a = byId.get(p.a);
        const b = byId.get(p.b);
        if (!a || !b) continue;

        // 拆段做渐变：alpha 在两端为 0、中间最亮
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
                COLOR_PIPE.r * k0, COLOR_PIPE.g * k0, COLOR_PIPE.b * k0,
                COLOR_PIPE.r * k1, COLOR_PIPE.g * k1, COLOR_PIPE.b * k1
            );
        }

        allEdges.push({
            ax: a.x, ay: a.y, az: a.z,
            bx: b.x, by: b.y, bz: b.z,
            speed: 0.00028 + 0.00022 * Math.min(p.w, 1),
            phase: Math.random(),
            w: Math.min(p.w, 1),
        });
    }

    if (pos.length === 0) return;

    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.Float32BufferAttribute(pos, 3));
    geom.setAttribute('color', new THREE.Float32BufferAttribute(col, 3));
    const mat = new THREE.LineBasicMaterial({
        vertexColors: true,
        transparent: true,
        // 10000+ 条边时任何高一点的透明度都会变成毛线网。
        // 默认几乎隐形，选中时才单独点亮——线是「关系」不是「内容」。
        // linewidth 在多数平台被忽略（恒 1px），正好符合 0.5~1px 的要求。
        opacity: 0.12,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
        fog: true,
    });
    pipeLines = new THREE.LineSegments(geom, mat);
    world.add(pipeLines);

    // 流光只给最强的 N 条边：全部都给就变成一片乱窜的光点
    const MAX_FLOW = 300;
    allEdges.sort((x, y) => y.w - x.w);
    flowEdges = allEdges.slice(0, MAX_FLOW);
    if (flowEdges.length === 0) return;

    // 流光 + 拖尾：每条边 FLOW_TRAIL 个点
    const total = flowEdges.length * FLOW_TRAIL;    const fPos = new Float32Array(total * 3);
    const fSize = new Float32Array(total);
    const fCol = new Float32Array(total * 3);
    const fSpike = new Float32Array(total);
    const fAlpha = new Float32Array(total);

    flowEdges.forEach((e, i) => {
        for (let k = 0; k < FLOW_TRAIL; k++) {
            const idx = i * FLOW_TRAIL + k;
            // 拖尾依次变小变暗
            const decay = Math.pow(0.55, k);
            fSize[idx] = (0.008 + 0.008 * e.w) * (1 - k * 0.15);
            fCol[idx * 3] = COLOR_FLOW.r;
            fCol[idx * 3 + 1] = COLOR_FLOW.g;
            fCol[idx * 3 + 2] = COLOR_FLOW.b;
            fSpike[idx] = 0;
            fAlpha[idx] = decay;
        }
    });

    const fGeom = new THREE.BufferGeometry();
    fGeom.setAttribute('position', new THREE.BufferAttribute(fPos, 3));
    fGeom.setAttribute('aSize', new THREE.BufferAttribute(fSize, 1));
    fGeom.setAttribute('aColor', new THREE.BufferAttribute(fCol, 3));
    fGeom.setAttribute('aSpike', new THREE.BufferAttribute(fSpike, 1));
    fGeom.setAttribute('aAlpha', new THREE.BufferAttribute(fAlpha, 1));
    /** @type {THREE.BufferAttribute} */ (fGeom.attributes.position).setUsage(THREE.DynamicDrawUsage);
    flowPoints = new THREE.Points(fGeom, makePointMaterial(6));
    world.add(flowPoints);
}

/** 推进流光与拖尾 */
function updateFlow(now) {
    if (!flowPoints || flowEdges.length === 0) return;
    const attr = flowPoints.geometry.attributes.position;
    const arr = attr.array;

    for (let i = 0; i < flowEdges.length; i++) {
        const e = flowEdges[i];
        for (let k = 0; k < FLOW_TRAIL; k++) {
            // 三角波：0→1→0，光点往返而不是瞬移回起点；
            // 拖尾按 k 往后偏移一点相位
            const raw = (now * e.speed + e.phase + k * 0.012) % 2;
            const t = raw <= 1 ? raw : 2 - raw;
            const idx = i * FLOW_TRAIL + k;
            arr[idx * 3] = e.ax + (e.bx - e.ax) * t;
            arr[idx * 3 + 1] = e.ay + (e.by - e.ay) * t;
            arr[idx * 3 + 2] = e.az + (e.bz - e.az) * t;
        }
    }
    attr.needsUpdate = true;
}

/** 建立邻接表：选中/悬停时判断「有无关联」 */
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
 * 高亮一批球（召回结果）。
 *
 * 多选只需要光晕提亮，不叠加脉冲与光环——同时亮 10 颗球都在呼吸会像故障。
 *
 * @param {string[]} ids
 * @param {number} [durationMs]
 */
export function highlightBalls(ids, durationMs = 0) {
    if (!scene || ids.length === 0) return;
    // 只给第一颗加选中特效：同时亮 10 颗都在呼吸会像故障
    selectBall(ids[0]);
    if (durationMs > 0) {
        setTimeout(() => selectBall(null), durationMs);
    }
}

/**
 * 选中一颗球：聚焦模式
 *
 * 之前是「把其他球压暗颜色」，结果被选中的球本身也跟着变白，整个屏过曝。
 * 现在改 alpha：选中 1.0、直接邻居 0.85、其余 0.06——背景真正暗下去，
 * 而不是靠加亮去「赢过」背景。
 */
export function selectBall(id) {
    if (!world) return;

    clearSelectFx();
    selectState.index = -1;
    selectState.ball = null;
    selectState.t = 0;

    if (!id) {
        restoreFocus();
        return;
    }
    const idx = ballIndexById.get(id);
    if (idx == null) return;
    const b = lastBalls[idx];
    if (!b) return;

    const maxSize = Math.max(...lastBalls.map((x) => x.size_effective), 1e-6);
    const logMax = Math.log1p(maxSize) || 1;
    const r = ballRadius(b.size_effective, logMax);

    selectState.index = idx;
    selectState.ball = { x: b.x, y: b.y, z: b.z, size: r };

    focusOn(idx);

    // 选中光晕：单点 Points，靠 fragment 羽化，没有硬边。
    // 之前用 TorusGeometry 实体环，放大后像十几年前的 PPT 动画。
    const g = new THREE.BufferGeometry();
    g.setAttribute('position', new THREE.BufferAttribute(new Float32Array([b.x, b.y, b.z]), 3));
    g.setAttribute('aSize', new THREE.BufferAttribute(new Float32Array([r * 7]), 1));
    g.setAttribute('aColor', new THREE.BufferAttribute(new Float32Array([0.55, 0.85, 1.0]), 3));
    g.setAttribute('aSpike', new THREE.BufferAttribute(new Float32Array([0]), 1));
    g.setAttribute('aAlpha', new THREE.BufferAttribute(new Float32Array([1]), 1));
    const halo = new THREE.Points(g, makePointMaterial(160));

    selectFx = new THREE.Group();
    selectFx.add(halo);
    selectFx.userData.halo = halo;
    world.add(selectFx);

    buildHighlightLines(id);
    buildSelectFlow(id);
}

/**
 * 选中连线的流光：光点从对端滑向选中的球
 *
 * 表示「记忆被召回」的方向——线只是静态关系，流光才有方向感。
 */
let selectFlow = null;
let selectFlowEdges = [];

function buildSelectFlow(id) {
    clearSelectFlow();
    if (!world) return;

    const byId = new Map(lastBalls.map((b) => [b.id, b]));
    const self = byId.get(id);
    if (!self) return;

    // 只取最强的 40 条：几百条边同时流光会变成噪点
    const related = lastPipes
        .filter((p) => p.a === id || p.b === id)
        .slice(0, 40);

    const edges = [];
    for (const p of related) {
        const peer = byId.get(p.a === id ? p.b : p.a);
        if (!peer) continue;
        edges.push({
            fx: peer.x, fy: peer.y, fz: peer.z,
            tx: self.x, ty: self.y, tz: self.z,
            phase: Math.random(),
            speed: 0.0016 + Math.random() * 0.0008,
        });
    }
    if (edges.length === 0) return;

    const TRAIL = 3;
    const n = edges.length * TRAIL;
    const pos = new Float32Array(n * 3);
    const size = new Float32Array(n);
    const col = new Float32Array(n * 3);
    const spike = new Float32Array(n);
    const alpha = new Float32Array(n);

    for (let i = 0; i < edges.length; i++) {
        for (let k = 0; k < TRAIL; k++) {
            const idx = i * TRAIL + k;
            size[idx] = 0.010 * (1 - k * 0.22);
            col[idx * 3] = 0.45;
            col[idx * 3 + 1] = 0.82;
            col[idx * 3 + 2] = 1.0;
            spike[idx] = 0;
            alpha[idx] = Math.pow(0.6, k);
        }
    }

    const g = new THREE.BufferGeometry();
    g.setAttribute('position', new THREE.BufferAttribute(pos, 3));
    g.setAttribute('aSize', new THREE.BufferAttribute(size, 1));
    g.setAttribute('aColor', new THREE.BufferAttribute(col, 3));
    g.setAttribute('aSpike', new THREE.BufferAttribute(spike, 1));
    g.setAttribute('aAlpha', new THREE.BufferAttribute(alpha, 1));
    /** @type {THREE.BufferAttribute} */ (g.attributes.position).setUsage(THREE.DynamicDrawUsage);
    selectFlow = new THREE.Points(g, makePointMaterial(5));
    world.add(selectFlow);
    selectFlowEdges = edges;
}

function clearSelectFlow() {
    if (selectFlow) {
        world?.remove(selectFlow);
        selectFlow.geometry.dispose();
        selectFlow.material.dispose();
        selectFlow = null;
    }
    selectFlowEdges = [];
}

/**
 * 选中球的边单独画一层
 *
 * 全局线压到 9% 后，选中时把它的边抬到 60%——「线是关系不是内容」，
 * 只在需要看关系的时候才出现。
 */
function buildHighlightLines(id) {
    clearHighlightLines();
    if (!world) return;

    const byId = new Map(lastBalls.map((b) => [b.id, b]));
    const self = byId.get(id);
    if (!self) return;

    const pos = [];
    for (const p of lastPipes) {
        if (p.a !== id && p.b !== id) continue;
        const peer = byId.get(p.a === id ? p.b : p.a);
        if (!peer) continue;
        pos.push(self.x, self.y, self.z, peer.x, peer.y, peer.z);
    }
    if (pos.length === 0) return;

    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.Float32BufferAttribute(pos, 3));
    const mat = new THREE.LineBasicMaterial({
        color: 0x5fc8ff,
        transparent: true,
        opacity: 0.6,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
        fog: true,
    });
    highlightLines = new THREE.LineSegments(geom, mat);
    world.add(highlightLines);
}

function clearHighlightLines() {
    if (highlightLines) {
        world?.remove(highlightLines);
        highlightLines.geometry.dispose();
        highlightLines.material.dispose();
        highlightLines = null;
    }
}

export function clearHighlight() {
    clearSelectFx();
    selectState.index = -1;
    selectState.ball = null;
    restoreFocus();
}

function clearSelectFx() {
    clearHighlightLines();
    clearSelectFlow();
    if (selectFx) {
        if (world) world.remove(selectFx);
        selectFx.traverse(disposeObject);
        selectFx = null;
    }
}

/** 选中特效动画：光晕呼吸（20%~80%，周期 2 秒） */
function updateSelectFx(now) {
    if (!selectFx || !selectState.ball) return;
    selectState.t = Math.min(1, selectState.t + 0.04);

    const halo = selectFx.userData.halo;
    if (!halo) return;

    const phase = Math.sin((now * Math.PI) / 1000);
    // 透明度 20%~80%，入场 300ms 淡入
    halo.material.uniforms.uMaxPixel.value = 160;
    halo.geometry.attributes.aAlpha.array[0] =
        (0.5 + phase * 0.3) * (0.4 + 0.6 * selectState.t);
    halo.geometry.attributes.aAlpha.needsUpdate = true;
    halo.geometry.attributes.aSize.array[0] =
        selectState.ball.size * (6.5 + phase * 0.8);
    halo.geometry.attributes.aSize.needsUpdate = true;

    // 流光：从对端滑向选中的球，拖尾依次落后
    if (selectFlow && selectFlowEdges.length > 0) {
        const arr = selectFlow.geometry.attributes.position.array;
        for (let i = 0; i < selectFlowEdges.length; i++) {
            const e = selectFlowEdges[i];
            for (let k = 0; k < 3; k++) {
                const t = (now * e.speed + e.phase + k * 0.05) % 1;
                const idx = i * 3 + k;
                arr[idx * 3] = e.fx + (e.tx - e.fx) * t;
                arr[idx * 3 + 1] = e.fy + (e.ty - e.fy) * t;
                arr[idx * 3 + 2] = e.fz + (e.tz - e.fz) * t;
            }
        }
        selectFlow.geometry.attributes.position.needsUpdate = true;
    }
}

/**
 * 聚焦：选中球最亮，直接邻居保持原样，其余按比例淡化
 *
 * 淡化用「自身 alpha × 0.62」而不是固定值：休眠球基准只有 0.40、
 * 点亮球是 0.85，统一压到同一个数会把两者的明暗层次一起抹平。
 */
function focusOn(keepIdx) {
    if (!glowPoints) return;
    const attr = glowPoints.geometry.attributes.aAlpha;
    const keepId = ballIds[keepIdx];
    const neighbors = adjacency.get(keepId) ?? new Set();

    for (let i = 0; i < attr.count; i++) {
        if (i === keepIdx) attr.array[i] = 1.0;
        else if (neighbors.has(ballIds[i])) attr.array[i] = 0.85;
        // 无关节点按自身基准 alpha 打折，而不是一律压到某个固定值——
        // 休眠球本来就只有 0.40，固定 0.26 等于没怎么变；
        // 按比例 0.62 折才是「比平时淡一些」，且保留了原有的明暗层次。
        else attr.array[i] = (glowBaseAlpha[i] ?? 0.4) * 0.62;
    }
    attr.needsUpdate = true;

    // 全局线几乎全隐，只留选中球的边（highlightLines）
    if (pipeLines) /** @type {THREE.Material} */ (pipeLines.material).opacity = 0.08;
    if (flowPoints) flowPoints.visible = false;
}

/** 恢复聚焦前的状态 */
function restoreFocus() {
    if (glowPoints && glowBaseAlpha.length === glowPoints.geometry.attributes.aAlpha.count) {
        const attr = glowPoints.geometry.attributes.aAlpha;
        attr.array.set(glowBaseAlpha);
        attr.needsUpdate = true;
    }
    if (pipeLines) /** @type {THREE.Material} */ (pipeLines.material).opacity = 0.12;
    if (flowPoints) flowPoints.visible = true;
}

// ------------------------------------------------------------
// 释放
// ------------------------------------------------------------

export function disposeScene() {
    if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
    }
    clearSelectFx();
    lastBalls = [];
    ballBaseColors = [];
    glowBaseAlpha = new Float32Array(0);
    ballIndexById = new Map();
    adjacency = new Map();
    flowEdges = [];

    disposeBalls();
    clearHighlightLines();
    lastPipes = [];
    for (const obj of [pipeLines, flowPoints, starField]) {
        if (!obj) continue;
        obj.geometry.dispose();
        disposeMaterial(obj.material);
    }
    pipeLines = null;
    flowPoints = null;
    starField = null;

    // Group 没有 geometry/material，必须遍历子对象逐个释放，
    // 否则直接 `.geometry.dispose()` 会抛 undefined（刷新按钮就崩在这里）。
    for (const group of [mansions, skyNebulae]) {
        if (!group) continue;
        group.traverse(disposeObject);
    }
    mansions = null;
    skyNebulae = null;

    if (backdrop) {
        backdrop.geometry.dispose();
        disposeMaterial(backdrop.material);
        backdrop = null;
    }
    if (bloom) {
        bloom.rtScene.dispose();
        bloom.rtBright.dispose();
        bloom.rtBlurA.dispose();
        bloom.rtBlurB.dispose();
        bloom.brightMat.dispose();
        bloom.blurMat.dispose();
        bloom.compMat.dispose();
        bloom = null;
    }
    if (scene?.background instanceof THREE.Texture) {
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
    for (const obj of [ballMesh, glowPoints]) {
        if (!obj) continue;
        world?.remove(obj);
        obj.geometry.dispose();
        disposeMaterial(obj.material);
    }
    ballMesh = null;
    glowPoints = null;
}

// ------------------------------------------------------------
// 拾取与交互
// ------------------------------------------------------------

export function onPick(cb) {
    pickCallback = cb;
}

export function sceneDiag() {
    return {
        hasRenderer: !!renderer,
        hasBloom: !!bloom,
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

// CDP 探针入口。挂到 window 上需要显式转型，否则 tsc 报 TS2339。
const debugWindow = /** @type {any} */ (window);
debugWindow.__sceneDiag = sceneDiag;
// 选中入口也暴露出来：CDP 探针要能验证脉冲/光环不报错，
// 又不想为了「点中某颗球」去反算屏幕坐标
debugWindow.__sceneSelect = selectBall;
debugWindow.__sceneDebug = () => ({
    world: !!world,
    ballIds: ballIds.length,
    indexMap: ballIndexById.size,
    lastBalls: lastBalls.length,
    baseColors: ballBaseColors.length,
    bloom: bloom ? [bloom.width, bloom.height] : null,
    sample: ballIds.slice(0, 3),
});

export function resize(canvas) {
    if (!renderer || !camera) return;
    const w = canvas.clientWidth || 1;
    const h = canvas.clientHeight || 1;
    renderer.setSize(w, h, false);
    camera.aspect = w / h;
    camera.updateProjectionMatrix();

    // 所有点精灵的像素换算都依赖视口高度
    const scale = pixelScale(h, camera?.fov ?? 50);
    for (const pts of [glowPoints, flowPoints, starField]) {
        const mat = /** @type {THREE.ShaderMaterial | undefined} */ (pts?.material);
        if (mat?.uniforms?.uPixelScale) mat.uniforms.uPixelScale.value = scale;
    }
    // Bloom 的 render target 必须跟着视口重建
    rebuildBloom(w, h);
}

function rebuildBloom(w, h) {
    const dpr = renderer.getPixelRatio();
    const pw = Math.max(1, Math.floor(w * dpr));
    const ph = Math.max(1, Math.floor(h * dpr));

    if (bloom && bloom.width === pw && bloom.height === ph) return;

    if (bloom) {
        bloom.rtScene.dispose();
        bloom.rtBright.dispose();
        bloom.rtBlurA.dispose();
        bloom.rtBlurB.dispose();
        bloom.brightMat.dispose();
        bloom.blurMat.dispose();
        bloom.compMat.dispose();
    }
    bloom = makeBloom(pw, ph);
}

// ------------------------------------------------------------
// 内部：颜色与几何
// ------------------------------------------------------------

function currentHeight() {
    return renderer?.domElement.clientHeight || 900;
}

/**
 * 球颜色
 *
 * 未点亮 + 低权重 → 极暗的深空蓝，几乎融入背景。这是 5000 球不成「灰毛球」
 * 的关键：大部分球本来就该看不见，看得见的是被点亮过的。
 */
function ballColor(b, maxSize, out) {
    if (b.lit_count === 0 && b.size_effective < maxSize * 0.3) {
        return out.copy(COLOR_DORMANT);
    }
    const tint = STATUS_TINT[b.status] ?? STATUS_TINT.active;
    // 不做 RGB 缩放。等比例压低 RGB 得到的是**灰**（饱和度不变但明度下降），
    // 这正是「怎么调都偏灰」的根源。亮度全部交给 alpha 与光晕尺寸控制，
    // 颜色只表达状态（白 / 冷白 / 暖白 / 淡粉）。
    out.setRGB(tint[0], tint[1], tint[2]);
    return out;
}

/**
 * 深空底色：跟随相机的全屏四边形
 *
 * 之前是放在世界坐标 z=-12 处的 26×26 平面，相机一转就转出视野，
 * 于是「蓝紫色只占一部分、其余露黑」。改成每帧贴在相机前方、按视锥
 * 尺寸缩放，无论怎么转、怎么缩放，背景永远铺满。
 *
 * 用贴图而不是真 3D 体积：星云的视觉本质就是「几团很淡的有色光」。
 */
function makeBackdrop() {
    const size = 2048;
    const c = document.createElement('canvas');
    c.width = c.height = size;
    const ctx = c.getContext('2d');

    // 确定性随机：星图不能每次刷新换个颜色分布
    let seed = 20261114;
    const rnd = () => {
        seed = (seed * 1664525 + 1013904223) >>> 0;
        return seed / 4294967296;
    };

    // 1) 底色：深蓝紫。纯黑会让星云看起来像贴上去的一块，
    //    底色本身带一点色相，整片背景才「有气体」。
    ctx.fillStyle = '#0a0e1c';
    ctx.fillRect(0, 0, size, size);

    // 2) 大尺度星云：蓝、紫、红、青四色混合，低透明度大量叠加
    const PALETTE = [
        [42, 75, 156],   // 深蓝
        [90, 58, 156],   // 紫
        [156, 58, 90],   // 暗红
        [42, 140, 156],  // 青
        [120, 70, 150],  // 品红紫
        [30, 96, 130],   // 蓝绿
    ];

    const blob = (cx, cy, r, rgb, a) => {
        const g = ctx.createRadialGradient(cx, cy, 0, cx, cy, r);
        g.addColorStop(0, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},${a})`);
        g.addColorStop(0.42, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},${a * 0.45})`);
        g.addColorStop(1, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0)`);
        ctx.fillStyle = g;
        ctx.beginPath();
        ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.fill();
    };

    // 90 团覆盖整个画布：半径 8%~30%，位置随机但不留空白
    for (let i = 0; i < 90; i++) {
        blob(
            rnd() * size,
            rnd() * size,
            size * (0.08 + rnd() * 0.22),
            PALETTE[Math.floor(rnd() * PALETTE.length)],
            0.025 + rnd() * 0.055
        );
    }

    // 3) 少量高光团：让某些区域明显更亮，形成「星系核心」的错觉
    for (let i = 0; i < 8; i++) {
        blob(
            rnd() * size,
            rnd() * size,
            size * (0.04 + rnd() * 0.08),
            PALETTE[Math.floor(rnd() * PALETTE.length)],
            0.10 + rnd() * 0.08
        );
    }

    // 4) 细颗粒噪声：消除渐变的色带（banding），让色彩过渡自然
    const img = ctx.getImageData(0, 0, size, size);
    const d = img.data;
    for (let i = 0; i < d.length; i += 4) {
        const n = (rnd() - 0.5) * 7;
        d[i] = Math.max(0, Math.min(255, d[i] + n));
        d[i + 1] = Math.max(0, Math.min(255, d[i + 1] + n));
        d[i + 2] = Math.max(0, Math.min(255, d[i + 2] + n));
    }
    ctx.putImageData(img, 0, 0);

    const tex = new THREE.CanvasTexture(c);
    tex.colorSpace = THREE.SRGBColorSpace;

    const geom = new THREE.PlaneGeometry(1, 1);
    const mat = new THREE.MeshBasicMaterial({
        map: tex,
        transparent: false,
        depthWrite: false,
        depthTest: false,
        fog: false,
    });
    const mesh = new THREE.Mesh(geom, mat);
    mesh.renderOrder = -1000;
    mesh.frustumCulled = false;
    return mesh;
}

/** 把底色贴在相机前方，按视锥尺寸铺满（多留 15% 余量防边缘露黑） */
function updateBackdrop() {
    if (!backdrop || !camera) return;
    const dist = 50;
    const h = 2 * Math.tan((camera.fov * Math.PI) / 360) * dist;
    const w = h * camera.aspect;
    backdrop.position.copy(camera.position);
    backdrop.quaternion.copy(camera.quaternion);
    backdrop.translateZ(-dist);
    backdrop.scale.set(w * 1.15, h * 1.15, 1);
}

/**
 * 星空：三层景深（数量按用户给定）
 *
 *   远景 400 颗  1px   亮度 20%~40%
 *   中景 100 颗  2~3px 亮度 50%~70%
 *   近景   6 颗  4~6px 带十字星芒
 *
 * 三层合并成一个 Points（用 aSize/aSpike 区分），只占 1 个 draw call。
 */
function makeStarField() {
    // 屏幕像素 → 世界单位的换算基准
    //
    // 点精灵的 `gl_PointSize = aSize * pixelScale / -mv.z`，星点在 r=60~130 处，
    // 若直接给世界尺寸会被除成 0.2px 而彻底消失。所以这里反过来算：
    // 先定「想要多少像素」，再乘距离除回像素比，得到与距离无关的视觉大小。
    const pxScale = pixelScale(currentHeight());
    const toWorldSize = (px, distance) => (px * distance) / pxScale;

    const LAYERS = [
        // count / 屏幕像素直径 / 亮度区间 / 球壳半径 / 是否带十字星芒
        { count: 400, px: [1.0, 1.6], bright: [0.20, 0.40], r: [60, 130], spike: 0 },
        { count: 100, px: [2.0, 3.2], bright: [0.50, 0.70], r: [30, 70], spike: 0 },
        { count: 6, px: [5.0, 8.0], bright: [0.80, 1.0], r: [14, 34], spike: 1 },
    ];

    const total = LAYERS.reduce((s, l) => s + l.count, 0);
    const pos = new Float32Array(total * 3);
    const size = new Float32Array(total);
    const col = new Float32Array(total * 3);
    const spike = new Float32Array(total);
    const alpha = new Float32Array(total).fill(1);

    let i = 0;
    for (const L of LAYERS) {
        for (let k = 0; k < L.count; k++, i++) {
            const r = L.r[0] + Math.random() * (L.r[1] - L.r[0]);
            const u = Math.random() * 2 - 1;
            const phi = Math.acos(u);
            const theta = Math.random() * Math.PI * 2;
            pos[i * 3] = r * Math.sin(phi) * Math.cos(theta);
            pos[i * 3 + 1] = r * Math.cos(phi);
            pos[i * 3 + 2] = r * Math.sin(phi) * Math.sin(theta);

            const px = L.px[0] + Math.random() * (L.px[1] - L.px[0]);
            size[i] = toWorldSize(px, r);

            // 亮度幂分布：多数偏暗、少数偏亮，才有疏密
            const b =
                L.bright[0] +
                Math.pow(Math.random(), 2.2) * (L.bright[1] - L.bright[0]);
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
    geom.setAttribute('aAlpha', new THREE.BufferAttribute(alpha, 1));

    return new THREE.Points(geom, makePointMaterial(9, false));
}


// ------------------------------------------------------------
// 二十八宿星图（天球背景）
// ------------------------------------------------------------

/**
 * 二十八宿距星与主要亮星（J2000 赤经 h、赤纬 °、相对亮度）
 *
 * 数据是真实的：每宿第一颗是该宿的「距星」（determinative star），
 * 后续 1~3 颗取自同宿星官的主要亮星，用来连成小折线。
 * 只用距星画点会是一圈孤立的点，连起来才看得出「星官」的形状。
 */
const MANSIONS = [
    // 东方苍龙
    { n: '角', s: [[13.4199, -11.1613, 1.0], [13.5787, -0.5958, 0.7]] },
    { n: '亢', s: [[14.2149, -10.2737, 0.8], [14.2694, -6.0006, 0.6]] },
    { n: '氐', s: [[14.8479, -16.0417, 0.9], [15.2037, -19.7917, 0.6]] },
    { n: '房', s: [[15.9810, -26.1141, 0.8], [15.9485, -29.2141, 0.7]] },
    { n: '心', s: [[16.4901, -26.4320, 1.0], [16.5980, -28.2160, 0.6]] },
    { n: '尾', s: [[16.8643, -38.0475, 0.9], [16.8360, -34.2933, 0.8]] },
    { n: '箕', s: [[18.0968, -30.4241, 0.8], [18.3499, -29.8281, 0.7]] },
    // 北方玄武
    { n: '斗', s: [[18.7610, -26.9907, 0.9], [18.4660, -25.4217, 0.7]] },
    { n: '牛', s: [[20.3500, -14.7814, 0.8], [20.3009, -12.5449, 0.7]] },
    { n: '女', s: [[20.7946, -9.4958, 0.8], [20.8775, -8.9833, 0.6]] },
    { n: '虚', s: [[21.5257, -5.5712, 0.8], [21.2616, 5.2478, 0.6]] },
    { n: '危', s: [[22.0964, -0.3199, 0.9], [22.2806, -7.7833, 0.6]] },
    { n: '室', s: [[23.0794, 15.2053, 0.9], [23.0629, 28.0828, 0.7]] },
    { n: '壁', s: [[0.2206, 15.1836, 0.8], [0.1398, 29.0904, 0.7]] },
    // 西方白虎
    { n: '奎', s: [[0.9535, 23.4214, 0.8], [0.6555, 24.4997, 0.6]] },
    { n: '娄', s: [[1.9107, 20.8080, 0.9], [1.8926, 19.2941, 0.6]] },
    { n: '胃', s: [[2.7242, 27.7072, 0.7], [2.7987, 29.2472, 0.6]] },
    { n: '昴', s: [[3.7478, 24.1133, 0.9], [3.7540, 24.4673, 0.7], [3.7410, 24.4673, 0.6]] },
    { n: '毕', s: [[4.4769, 19.1804, 1.0], [4.5987, 16.5093, 0.9]] },
    { n: '觜', s: [[5.5856, 9.9342, 0.6], [5.5792, 9.4894, 0.6]] },
    { n: '参', s: [[5.5334, -0.2991, 0.9], [5.2423, -8.2016, 1.0], [5.4188, 6.3497, 0.8]] },
    // 南方朱雀
    { n: '井', s: [[6.3826, 22.5136, 0.7], [6.6285, 16.3993, 0.8]] },
    { n: '鬼', s: [[8.5266, 18.0942, 0.7], [8.7448, 18.1542, 0.6]] },
    { n: '柳', s: [[8.6274, 5.7038, 0.7], [8.6470, 3.3416, 0.6]] },
    { n: '星', s: [[9.4598, -8.6586, 0.9], [9.4664, -2.7803, 0.6]] },
    { n: '张', s: [[9.8579, -14.8466, 0.7], [10.1765, -12.3540, 0.6]] },
    { n: '翼', s: [[10.9962, -18.2990, 0.8], [11.4147, -17.6840, 0.6]] },
    { n: '轸', s: [[12.2634, -17.5419, 0.8], [12.1687, -16.5152, 0.6]] },
];

/** 天球半径：远在球体之外，不参与雾效 */
const SKY_RADIUS = 30;

/**
 * 二十八宿星图
 *
 * 赤经赤纬 → 3D：x = cos(δ)cos(α)，y = sin(δ)，z = cos(δ)sin(α)。
 * 这是标准的赤道坐标到直角坐标映射，星与星之间的相对位置是真实的。
 */
function makeMansions() {
    const group = new THREE.Group();
    const pos = [];
    const size = [];
    const col = [];
    const spike = [];
    const alpha = [];
    const linePos = [];

    const toVec = (raH, decDeg) => {
        const ra = (raH / 24) * Math.PI * 2;
        const dec = (decDeg * Math.PI) / 180;
        return [
            SKY_RADIUS * Math.cos(dec) * Math.cos(ra),
            SKY_RADIUS * Math.sin(dec),
            SKY_RADIUS * Math.cos(dec) * Math.sin(ra),
        ];
    };

    for (const m of MANSIONS) {
        const pts = m.s.map(([ra, dec]) => toVec(ra, dec));
        pts.forEach((v, i) => {
            pos.push(v[0], v[1], v[2]);
            // 世界尺寸：R=30 处 1.0 约等于 32px。原先 0.22~0.50 只有 4~9px，
            // 在天球上几乎看不见，所以整体放大约 4 倍。
            size.push(0.50 + 0.60 * m.s[i][2]);
            // 亮星偏白蓝，暗星偏青灰
            const k = m.s[i][2];
            col.push(0.55 + 0.4 * k, 0.68 + 0.3 * k, 0.85 + 0.15 * k);
            spike.push(m.s[i][2] > 0.85 ? 1 : 0);
            alpha.push(0.35 + 0.5 * k);
        });
        // 折线连线
        for (let i = 0; i + 1 < pts.length; i++) {
            linePos.push(...pts[i], ...pts[i + 1]);
        }
    }

    const g = new THREE.BufferGeometry();
    g.setAttribute('position', new THREE.Float32BufferAttribute(pos, 3));
    g.setAttribute('aSize', new THREE.Float32BufferAttribute(size, 1));
    g.setAttribute('aColor', new THREE.Float32BufferAttribute(col, 3));
    g.setAttribute('aSpike', new THREE.Float32BufferAttribute(spike, 1));
    g.setAttribute('aAlpha', new THREE.Float32BufferAttribute(alpha, 1));
    group.add(new THREE.Points(g, makePointMaterial(48, false)));

    const lg = new THREE.BufferGeometry();
    lg.setAttribute('position', new THREE.Float32BufferAttribute(linePos, 3));
    const lm = new THREE.LineBasicMaterial({
        color: 0x3a6ea5,
        transparent: true,
        opacity: 0.20,
        blending: THREE.AdditiveBlending,
        depthWrite: false,
        depthTest: false,
        fog: false,
    });
    group.add(new THREE.LineSegments(lg, lm));

    return group;
}


/**
 * 圆形柔光纹理（128×128），星云 Sprite 共用一张
 */
function makeGlowTexture() {
    const n = 128;
    const c = document.createElement('canvas');
    c.width = c.height = n;
    const ctx = c.getContext('2d');
    const g = ctx.createRadialGradient(n / 2, n / 2, 0, n / 2, n / 2, n / 2);
    g.addColorStop(0, 'rgba(255,255,255,1)');
    g.addColorStop(0.25, 'rgba(255,255,255,0.55)');
    g.addColorStop(0.6, 'rgba(255,255,255,0.12)');
    g.addColorStop(1, 'rgba(255,255,255,0)');
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, n, n);
    const tex = new THREE.CanvasTexture(c);
    tex.colorSpace = THREE.SRGBColorSpace;
    return tex;
}

/**
 * 天球上的随机星云（纯装饰）
 *
 * 二十八宿只是一圈星点，中间大片空黑会让「背景层」显得单薄。
 * 这里撒一批 billboard Sprite，颜色取自与背景同一套色池，
 * 位置和大小用固定种子生成——每次刷新是同一片星云。
 */
function makeSkyNebulae() {
    const group = new THREE.Group();
    const tex = makeGlowTexture();

    const PALETTE = [
        [0.28, 0.45, 0.85], // 蓝
        [0.55, 0.35, 0.85], // 紫
        [0.85, 0.35, 0.50], // 暗红
        [0.25, 0.75, 0.82], // 青
        [0.68, 0.40, 0.80], // 品红紫
    ];

    let seed = 424242;
    const rnd = () => {
        seed = (seed * 1664525 + 1013904223) >>> 0;
        return seed / 4294967296;
    };

    const COUNT = 34;
    for (let i = 0; i < COUNT; i++) {
        const rgb = PALETTE[Math.floor(rnd() * PALETTE.length)];
        const mat = new THREE.SpriteMaterial({
            map: tex,
            color: new THREE.Color(rgb[0], rgb[1], rgb[2]),
            transparent: true,
            opacity: 0.07 + rnd() * 0.10,
            blending: THREE.AdditiveBlending,
            depthWrite: false,
            depthTest: false,
            fog: false,
        });
        const sp = new THREE.Sprite(mat);

        // 球面均匀采样方向
        const u = rnd() * 2 - 1;
        const phi = Math.acos(u);
        const theta = rnd() * Math.PI * 2;
        const R = 33 + rnd() * 20;
        sp.position.set(
            R * Math.sin(phi) * Math.cos(theta),
            R * Math.cos(phi),
            R * Math.sin(phi) * Math.sin(theta)
        );

        // 世界尺寸：R≈40 处 12 单位约等于 290px，够铺开一片
        const size = 10 + rnd() * 26;
        sp.scale.set(size, size, 1);
        sp.renderOrder = -900;
        group.add(sp);
    }

    return group;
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
    syncFog();
}

/**
 * 同步雾效范围
 *
 * 雾的相对位置必须跟着相机距离走：固定 near/far 在拉远后整个球都糊掉，
 * 拉近后又完全没雾。星点与星云不参与雾（它们在 r=60~130 处，会被全吞）。
 */
function syncFog() {
    const r = Math.max(orbit.radius, 0.5);
    // 1/d² 归一化：dist ≈ r 时约 0.63 遮蔽，dist ≈ r+1 时约 0.87
    const density = FOG.densityScale / (r * r);
    for (const pts of [glowPoints, flowPoints, selectFlow]) {
        const u = pts && pts.material && pts.material.uniforms;
        if (!u || !u.uFogDensity) continue;
        u.uFogDensity.value = density;
    }
}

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

        // 悬停节流 100ms：InstancedMesh raycast 是 O(n)，5000 球每帧都做会卡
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
        const moved = Math.hypot(e.clientX - downPos.x, e.clientY - downPos.y);
        if (moved < 4) {
            const id = pickAt(canvas, e.clientX, e.clientY);
            // 场景自己先处理：命中就聚焦，点空白就取消。
            // 之前只在命中球时才回调，于是点背景什么都发生不了。
            selectBall(id);
            if (pickCallback) pickCallback(id ?? '');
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
