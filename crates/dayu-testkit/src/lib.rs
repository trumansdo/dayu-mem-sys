//! dayu-testkit: 测试夹具与辅助函数
//!
//! 提供 sample_ball()、sample_pipe()、sample_config() 等夹具函数。
//! 供所有 crate 的测试使用。

use chrono::Utc;
use dayu_domain::traits::*;
use dayu_domain::types::*;

// ============================================================
// 测试目录
// ============================================================

/// 测试产物根目录：`<workspace>/test/artifacts/_testkit`
///
/// 与 `test/artifacts/<时间戳>-<场景名>/` 同层，但用 `_testkit` 前缀区分——
/// 它是单元测试的散装产物，不是一次有场景声明的运行。
/// `test/artifacts/` 已在 .gitignore 里，整个目录可删。
pub fn test_root() -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/artifacts/_testkit");
    std::fs::create_dir_all(&root).expect("创建 test/artifacts/_testkit 目录失败");
    root
}

/// 本次测试进程的产物根目录：`test/out/run-<时间戳>-<pid>/`
///
/// 每个测试二进制进程一个目录，进程内所有 `temp_dir` 都落在它下面。
/// **跑完不删**——要能事后翻 db、日志、指标对比行为。
fn run_dir() -> &'static std::path::Path {
    static RUN: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    RUN.get_or_init(|| {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        // 测试二进制名（去掉 cargo 追加的哈希后缀），让目录一眼看出是哪个 crate 产生的
        let suite = std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .and_then(|name| {
                name.split('-')
                    .next()
                    .map(str::to_string)
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "test".to_string());
        // 加 pid：同一 crate 的多个测试二进制（unit + 多个 integration）
        // 会在同一秒启动，只用「crate 名 + 时间戳」会撞目录，导致
        // 数据库文件被另一个进程覆盖（表现为随机的 storage 测试失败）。
        let pid = std::process::id();
        let dir = test_root().join(format!("run-{suite}-{stamp}-{pid}"));
        std::fs::create_dir_all(&dir).expect("创建测试运行目录失败");
        dir
    })
}

/// 在本次运行目录下创建**保留**的测试目录，返回其路径
///
/// 不返回 `TempDir`：产物要在测试结束后仍可查看。
/// 需要清理时手动删 `test/out/run-*`，或跑 `cargo test` 前自行清空。
pub fn temp_dir(prefix: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = run_dir().join(format!("{prefix}{seq}"));
    std::fs::create_dir_all(&dir).expect("创建测试目录失败");
    dir
}

// ============================================================
// ONNX Runtime 动态库定位
// ============================================================

/// 让 `ort` 的 `load-dynamic` 找到仓库自带的 ONNX Runtime
///
/// `ort` 只认环境变量 `ORT_DYLIB_PATH`，找不到就退回系统 `PATH`——而系统里
/// 常有一个更旧的 `onnxruntime.dll`（比如 1.17.1），版本不满足会直接 panic，
/// 报错还指向裸文件名 `onnxruntime.dll` 而不是我们的路径，很难看出是找错了文件。
///
/// 这里在**进程内**补上环境变量，条件是：
/// - 用户没自己设 `ORT_DYLIB_PATH`（尊重显式覆盖）
/// - 仓库里确实有 `models/onnxruntime/lib/onnxruntime.dll`
///
/// 用 `set_var` 是因为 `ort` 在首次建 Session 时读环境变量，没有别的方式传路径。
/// 必须在任何 ONNX 调用之前执行——所以调用方应放在 `OnceLock`/`LazyLock`
/// 初始化的最前面。
pub fn ensure_ort_dylib() {
    if std::env::var_os("ORT_DYLIB_PATH").is_some() {
        return;
    }
    let dll = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/onnxruntime/lib/onnxruntime.dll");
    if !dll.exists() {
        return; // 没自带运行时，交给 ort 自己找
    }
    // SAFETY: 在 `OnceLock`/`LazyLock` 初始化里调用，此时没有并发读取该变量的代码。
    unsafe { std::env::set_var("ORT_DYLIB_PATH", &dll) };
}

/// 取 ONNX 模型与 tokenizer 的路径，**找不到就 panic**
///
/// 环境变量优先（`DAYU_EMBEDDING_MODEL_PATH` / `DAYU_EMBEDDING_TOKENIZER_PATH`），
/// 否则用仓库内默认位置 `models/infinilabs/pizza-embed-zh-small-v1/`。
///
/// 为什么找不到要 panic 而不是跳过：跳过会让整套 ONNX 测试在缺少模型时**静默变绿**，
/// 看着 100% 通过，其实一个都没跑。这个坑真实发生过——`models/infinilabs` 曾是
/// cygwin 符号链接，原生 Windows 二进制解析不了 `/cygdrive/...` 目标，
/// `Path::exists()` 恒为 false，所有 ONNX 用例安静地走跳过分支。
///
/// 要跑 ONNX 测试就必须有模型；没有就红，让人去补模型或关掉 `onnx` feature。
pub fn require_onnx_model_paths() -> (std::path::PathBuf, std::path::PathBuf) {
    let default_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/infinilabs/pizza-embed-zh-small-v1");
    let model = std::env::var_os("DAYU_EMBEDDING_MODEL_PATH")
        .map_or_else(|| default_dir.join("onnx/model.onnx"), std::path::PathBuf::from);
    let tokenizer = std::env::var_os("DAYU_EMBEDDING_TOKENIZER_PATH")
        .map_or_else(|| default_dir.join("tokenizer.json"), std::path::PathBuf::from);

    let missing: Vec<String> = [(model.as_path(), "模型"), (tokenizer.as_path(), "tokenizer")]
        .iter()
        .filter(|(p, _)| !p.exists())
        .map(|(p, what)| format!("  {what}: {}", p.display()))
        .collect();

    assert!(
        missing.is_empty(),
        "ONNX 测试需要真实模型，但以下文件不存在：\n{}\n\n处理方式：\n1. 确认 `models/infinilabs` 是**目录联接（junction）**而不是 cygwin 符号链接——Windows 上 `ln -s` 生成的是 `/cygdrive/...` 目标，原生二进制读不到：\n   New-Item -ItemType Junction -Path 'models\\infinilabs' -Target 'E:\\dev_data\\huggingface_models\\infinilabs'\n2. 或用环境变量指定：DAYU_EMBEDDING_MODEL_PATH / DAYU_EMBEDDING_TOKENIZER_PATH\n3. 不想跑 ONNX 测试就不要开 `--features onnx`",
        missing.join("\n")
    );
    (model, tokenizer)
}

// ============================================================
// 球夹具
// ============================================================

/// 创建一个简单测试球
pub fn sample_ball(id: u64, size: f64, embedding: Vec<f32>) -> Ball {
    Ball {
        id: BallId(id),
        embedding,
        ball_stored_size: size,
        ball_size_ceiling: 10.0,
        content_list: vec![],
        content_list_max: 5,
        last_watered: Utc::now(),
        ball_stability: 7.0,
        lit_count: 0,
        status: BallStatus::Active,
        domain: None,
        created_at: Utc::now(),
        schema_version: 1,
        revision: 0,
    }
}

/// 创建带内容的测试球
pub fn sample_ball_with_content(id: u64, size: f64, embedding: Vec<f32>, texts: &[&str]) -> Ball {
    let mut ball = sample_ball(id, size, embedding);
    for (i, text) in texts.iter().enumerate() {
        ball.content_list.push(Content {
            id: ContentId(i as u64),
            text: text.to_string(),
            encoding: ContentEncoding::Raw,
            source: TurnId(format!("turn_{}", i)),
            injected_count: 0,
            status: ContentStatus::Active,
            created_at: Some(Utc::now()),
        });
    }
    ball
}

/// 创建一批测试球（确定性嵌入）
pub fn sample_balls(count: u64) -> Vec<Ball> {
    (0..count)
        .map(|i| {
            let emb = vec![(i + 1) as f32 / count as f32; 512];
            sample_ball(i, 1.0 + (i as f64 * 0.5), emb)
        })
        .collect()
}

// ============================================================
// 管道夹具
// ============================================================

/// 创建测试管道
pub fn sample_pipe(id: u64, a: u64, b: u64, weight: f64) -> Pipe {
    let (a_id, b_id) = if a < b { (a, b) } else { (b, a) };
    Pipe {
        id: PipeId(id),
        a: BallId(a_id),
        b: BallId(b_id),
        pipe_base_thickness: weight,
        pipe_stability: 3.0,
        last_blocked_at: None,
        blocked_pass_count_stored: 0,
        last_flowed: Utc::now(),
        source: PipeSource::NewBall,
        status: PipeStatus::Active,
        revision: 0,
    }
}

/// 创建一批管道连接链式球
pub fn sample_chain_pipes(ball_count: u64, weight: f64) -> Vec<Pipe> {
    (0..ball_count - 1)
        .map(|i| sample_pipe(i, i, i + 1, weight))
        .collect()
}

// ============================================================
// 裁决夹具
// ============================================================

/// 创建测试裁决（产生新球）
///
/// `belong_confidence` 决定三档：`< 0.5` → Confirmed，`[0.5, 0.7)` → Tentative。
pub fn sample_verdict_new_ball(belong_confidence: f64) -> Verdict {
    Verdict {
        should_judge: true,
        offset_direction: "neutral".into(),
        emotion_valence: 0.0,
        emotion_intensity: 0.5,
        hit_dimensions: vec![],
        belongs_to: None,
        belong_confidence,
        reason: "new concept".into(),
    }
}

/// 创建测试裁决（归属已有球）
pub fn sample_verdict_belong(belongs_to: u64, confidence: f64) -> Verdict {
    Verdict {
        should_judge: true,
        offset_direction: "neutral".into(),
        emotion_valence: 0.0,
        emotion_intensity: 0.5,
        hit_dimensions: vec![],
        belongs_to: Some(BallId(belongs_to)),
        belong_confidence: confidence,
        reason: "related to existing".into(),
    }
}

/// 创建测试裁决（不起念）
pub fn sample_verdict_skip() -> Verdict {
    Verdict {
        should_judge: false,
        offset_direction: "neutral".into(),
        emotion_valence: 0.0,
        emotion_intensity: 0.0,
        hit_dimensions: vec![],
        belongs_to: None,
        belong_confidence: 0.0,
        reason: "insignificant".into(),
    }
}

// ============================================================
// 配置夹具
// ============================================================

/// 默认测试配置（所有系数宽松，便于测试流动）
pub fn sample_config() -> std::sync::Arc<dayu_domain::types::Config> {
    // 测试基准显式钉住注水量，**不跟随生产默认值**。
    //
    // 生产默认是 6.0（要够过单跳阻力门槛），但引擎测试验的是「水量守恒、
    // 逐跳衰减、分配比例」这些代数关系——它们必须用能一眼算清的小数字，
    // 否则每个断言都要跟着改。让测试依赖生产默认值，等于把「调参」和
    // 「回归」绑在一起。
    std::sync::Arc::new(dayu_domain::types::Config {
        total_water_budget: 1.0,
        ..dayu_domain::types::Config::default()
    })
}

// ============================================================
// 子图夹具
// ============================================================

/// 构建链式子图：ball_0 — pipe_0 — ball_1 — pipe_1 — ... — ball_{n-1}
pub fn build_chain_graph(n: u64) -> (Vec<Ball>, Vec<Pipe>) {
    let balls = sample_balls(n);
    let pipes = sample_chain_pipes(n, 0.5);
    (balls, pipes)
}

/// 构建细管道链：w=0.1，用于测试损失放大效应
pub fn build_thin_pipe_chain(n: u64) -> (Vec<Ball>, Vec<Pipe>) {
    let balls = sample_balls(n);
    let pipes = sample_chain_pipes(n, 0.1);
    (balls, pipes)
}

/// 构建粗管道链：w=0.9，用于测试损失最小化
pub fn build_thick_pipe_chain(n: u64) -> (Vec<Ball>, Vec<Pipe>) {
    let balls = sample_balls(n);
    let pipes = sample_chain_pipes(n, 0.9);
    (balls, pipes)
}

/// 构建星型子图：中心球连接所有外围球
pub fn build_star_graph(center_id: u64, satellite_count: u64) -> (Vec<Ball>, Vec<Pipe>) {
    let mut balls = vec![sample_ball(center_id, 5.0, vec![0.5; 512])];
    let mut pipes = Vec::new();
    for i in 0..satellite_count {
        let sid = center_id + 1 + i;
        balls.push(sample_ball(sid, 1.0, vec![0.1 * (i + 1) as f32; 512]));
        pipes.push(sample_pipe(i, center_id, sid, 0.3));
    }
    (balls, pipes)
}

// ============================================================
// Mock 实现
// ============================================================

/// Mock 时钟：固定时间
pub struct MockClock(pub chrono::DateTime<Utc>);

impl Clock for MockClock {
    fn now(&self) -> chrono::DateTime<Utc> {
        self.0
    }
}

// ============================================================
// 断言辅助
// ============================================================

/// 断言球大小在结算后符合预期
pub fn assert_ball_size(ball: &Ball, expected_min: f64, expected_max: f64) {
    assert!(
        ball.ball_stored_size >= expected_min && ball.ball_stored_size <= expected_max,
        "ball {} size {} not in [{}, {}]",
        ball.id.0,
        ball.ball_stored_size,
        expected_min,
        expected_max
    );
}

/// 断言管道粗细在结算后符合预期
pub fn assert_pipe_weight(pipe: &Pipe, expected_min: f64, expected_max: f64) {
    assert!(
        pipe.pipe_base_thickness >= expected_min && pipe.pipe_base_thickness <= expected_max,
        "pipe {} weight {} not in [{}, {}]",
        pipe.id.0,
        pipe.pipe_base_thickness,
        expected_min,
        expected_max
    );
}

// ============================================================
// 判别器夹具
// ============================================================

/// 创建测试用 JudgeInput
pub fn sample_judge_input(text: &str, embedding: Vec<f32>) -> JudgeInput {
    JudgeInput {
        candidate_text: text.to_string(),
        candidate_embedding: embedding,
        recent_window: vec!["上一句话".to_string()],
        candidate_archetypes: vec![(BallId(1), 0.5)],
        candidate_summaries: vec![(BallId(1), "上一句话".to_string())],
    }
}

/// 创建测试用 Verdict
///
/// `belong_confidence` 同时驱动 `should_judge`（> 0 才算起念）与三档判定。
pub fn sample_verdict(belong_confidence: f64, belongs_to: Option<BallId>) -> Verdict {
    Verdict {
        should_judge: belong_confidence > 0.0,
        offset_direction: String::new(),
        emotion_valence: 0.0,
        emotion_intensity: 0.0,
        hit_dimensions: vec![],
        belongs_to,
        belong_confidence,
        reason: "test verdict".to_string(),
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_ball_has_correct_id() {
        let ball = sample_ball(42, 3.0, vec![0.1; 512]);
        assert_eq!(ball.id, BallId(42));
        assert_eq!(ball.ball_stored_size, 3.0);
        assert_eq!(ball.status, BallStatus::Active);
    }

    #[test]
    fn sample_pipe_is_undirected_order() {
        let pipe = sample_pipe(1, 10, 5, 0.5);
        assert_eq!(pipe.a, BallId(5));
        assert_eq!(pipe.b, BallId(10));
        assert_eq!(pipe.pipe_base_thickness, 0.5);
    }

    #[test]
    fn build_chain_graph_correct_size() {
        let (balls, pipes) = build_chain_graph(5);
        assert_eq!(balls.len(), 5);
        assert_eq!(pipes.len(), 4);
    }
}
