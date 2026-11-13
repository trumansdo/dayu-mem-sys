//! dayu-config: 配置加载、热更新、版本化
//!
//! TOML 解析 → ConfigSnapshot → arc-swap 热更新。
//! 所有系数、阈值、预算可配置。
//!
//! 热更新（`reload` / `update`）会把磁盘上的旧配置备份成
//! `{文件名}.{时间戳}.bak`，再把新配置规范化写回原路径。
//! 备份保留用户手写的注释与字段顺序；写回的是 `toml::to_string_pretty`
//! 的输出，因此原文件里的注释会在热更新后消失——这是“重新生成”的代价。

pub mod audit;

use arc_swap::ArcSwap;
use dayu_domain::types::{Config, ConsolidationConfig, MergeConfig, SplitConfig};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ============================================================
// 错误类型
// ============================================================

/// 配置错误
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("TOML 解析错误: {0}")]
    TomlParse(#[from] toml::de::Error),

    #[error("TOML 序列化错误: {0}")]
    TomlSerialize(#[from] toml::ser::Error),

    #[error("配置校验失败: {0}")]
    Validation(String),
}

// ============================================================
// ConfigManager
// ============================================================

/// 配置管理器：持有热更新配置
pub struct ConfigManager {
    inner: ArcSwap<Config>,
    /// 关联的配置文件路径。
    ///
    /// `Some` 时，热更新会先备份旧文件再把新配置写回同一路径；
    /// `None`（`with_default` 创建）时只改内存快照。
    path: Option<PathBuf>,
}

impl ConfigManager {
    /// 用默认配置创建
    pub fn with_default() -> Self {
        Self {
            inner: ArcSwap::from(Arc::new(Config::default())),
            path: None,
        }
    }

    /// 从 TOML 文件加载配置，失败时回退到默认值
    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let content = std::fs::read_to_string(path)?;
        let config: Config = toml::from_str(&content)?;
        validate_config(&config)?;
        Ok(Self {
            inner: ArcSwap::from(Arc::new(config)),
            path: Some(path.to_path_buf()),
        })
    }

    /// 从 TOML 文件加载，合并默认值（文件中缺失的字段用默认值）
    pub fn from_file_or_default(path: &Path) -> Result<Self, ConfigError> {
        match Self::from_file(path) {
            Ok(mgr) => Ok(mgr),
            Err(_) => {
                tracing::warn!("配置加载失败，使用默认配置: {}", path.display());
                Ok(Self::with_default())
            }
        }
    }

    /// 获取当前配置快照
    pub fn snapshot(&self) -> Arc<Config> {
        self.inner.load_full()
    }

    /// 热更新：从文件重新加载配置
    ///
    /// 先把磁盘上的当前文件备份成 `{文件名}.{时间戳}.bak`（保留手写注释），
    /// 再把解析出的配置规范化写回同一路径。校验失败时文件与快照都不动。
    pub fn reload(&self, path: &Path) -> Result<Arc<Config>, ConfigError> {
        let content = std::fs::read_to_string(path)?;
        let config: Config = toml::from_str(&content)?;
        validate_config(&config)?;
        self.replace(path, config)
    }

    /// 热更新：直接设置配置
    ///
    /// 有关联文件时先备份再写回；否则只更新内存快照（由调用方负责持久化）。
    pub fn update(&self, config: Config) -> Result<Arc<Config>, ConfigError> {
        validate_config(&config)?;
        match self.path.clone() {
            Some(path) => self.replace(&path, config),
            None => {
                tracing::warn!("ConfigManager 没有关联文件，热更新只改内存、不落盘");
                Ok(self.store(config))
            }
        }
    }

    /// 备份旧文件 → 规范化写回新配置 → 替换内存快照
    fn replace(&self, path: &Path, config: Config) -> Result<Arc<Config>, ConfigError> {
        if path.exists() {
            let bak = unique_backup_path(path);
            std::fs::copy(path, &bak)?;
            tracing::info!(backup = %bak.display(), "旧配置已备份");
        }
        let body = toml::to_string_pretty(&config)?;
        write_config(path, body.as_bytes())?;
        Ok(self.store(config))
    }

    fn store(&self, config: Config) -> Arc<Config> {
        let arc = Arc::new(config);
        self.inner.store(Arc::clone(&arc));
        arc
    }
}

impl Default for ConfigManager {
    fn default() -> Self {
        Self::with_default()
    }
}

// ============================================================
// 热更新的落盘辅助
// ============================================================

/// 生成不冲突的备份路径：`{path}.{YYYYMMDD-HHMMSS}.bak`
///
/// 同一秒内连续热更新时追加 `-1` `-2`，不覆盖已有备份。
fn unique_backup_path(path: &Path) -> PathBuf {
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let base = format!("{}.{ts}", path.display());
    let mut candidate = PathBuf::from(format!("{base}.bak"));
    let mut n = 1;
    while candidate.exists() {
        candidate = PathBuf::from(format!("{base}-{n}.bak"));
        n += 1;
    }
    candidate
}

/// 写配置：先写 `.tmp` 再改名，避免中途失败留下半截文件
///
/// Windows 上 `rename` 不覆盖已存在文件，故先删除目标——即使此时崩溃，
/// 备份文件仍在，配置不会丢。
fn write_config(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    std::fs::rename(&tmp, path)
}

// ============================================================
// 配置校验
// ============================================================

/// 校验配置合法性
pub fn validate_config(config: &Config) -> Result<(), ConfigError> {
    if config.max_flow_depth == 0 {
        return Err(ConfigError::Validation(
            "max_flow_depth 必须 > 0".into(),
        ));
    }
    if config.max_lit_ball_count == 0 {
        return Err(ConfigError::Validation(
            "max_lit_ball_count 必须 > 0".into(),
        ));
    }
    if config.start_top_n == 0 {
        return Err(ConfigError::Validation(
            "start_top_n 必须 > 0".into(),
        ));
    }
    // 条目 8「除零防御」：下限不能是 0。
    // threshold=0 等于「任何球都是起始球」，会让注水分配的 Σcos 可能为 0；
    // 而 0 余弦的起始球与输入毫无关系，这属于「无球超阈值」而非「有起点」。
    // 这种配置不是「更宽松」，是把边界态放进了系统，所以在 init 阶段就拒掉。
    if config.start_ball_threshold <= 0.0 || config.start_ball_threshold > 1.0 {
        return Err(ConfigError::Validation(format!(
            "start_ball_threshold 必须在 (0,1] 范围内，当前: {}",
            config.start_ball_threshold
        )));
    }
    if config.start_ball_relative_threshold <= 0.0 || config.start_ball_relative_threshold > 1.0 {
        return Err(ConfigError::Validation(format!(
            "start_ball_relative_threshold 必须在 (0,1] 范围内，当前: {}",
            config.start_ball_relative_threshold
        )));
    }

    // 条目 16/17/20：新球创建参数
    let c = &config.create;
    if c.size_init_min < 0.0 || c.size_init_factor < 0.0 {
        return Err(ConfigError::Validation(format!(
            "size_init_min / size_init_factor 不能为负，当前: {} / {}",
            c.size_init_min, c.size_init_factor
        )));
    }
    if c.ball_stability_init <= 0.0 {
        return Err(ConfigError::Validation(format!(
            "ball_stability_init 必须 > 0，当前: {}",
            c.ball_stability_init
        )));
    }
    if c.new_pipe_threshold <= 0.0 || c.new_pipe_threshold > 1.0 {
        return Err(ConfigError::Validation(format!(
            "new_pipe_threshold 必须在 (0,1] 范围内，当前: {}",
            c.new_pipe_threshold
        )));
    }
    if c.new_pipe_top_k == 0 {
        return Err(ConfigError::Validation(
            "new_pipe_top_k 必须 ≥ 1（0 等于新球永远孤岛，请显式关闭接图而不是置 0）".into(),
        ));
    }
    if !(0.0..=1.0).contains(&c.new_pipe_initial_factor) {
        return Err(ConfigError::Validation(format!(
            "new_pipe_initial_factor 必须在 [0,1] 范围内，当前: {}",
            c.new_pipe_initial_factor
        )));
    }
    if c.embedding_blend_beta <= 0.0 || c.embedding_blend_beta > 1.0 {
        return Err(ConfigError::Validation(format!(
            "embedding_blend_beta 必须在 (0,1] 范围内，当前: {}",
            c.embedding_blend_beta
        )));
    }
    if !(0.0..=1.0).contains(&c.co_activation_initial) {
        return Err(ConfigError::Validation(format!(
            "co_activation_initial 必须在 [0,1] 范围内，当前: {}",
            c.co_activation_initial
        )));
    }
    // 条目 16 的联合约束：`size_init_min` 的保底必须在「第一次被注水」时仍成立，
    // 而不是只在创建瞬间成立。取 7 天作为「创建到首次被注水」的预期间隔。
    const DT_FIRST_DAYS: f64 = 7.0;
    let first_supplement = c.size_init_min
        * (-DT_FIRST_DAYS / c.ball_stability_init).exp()
        * config.supplement_ratio;
    if first_supplement < config.min_water_threshold {
        return Err(ConfigError::Validation(format!(
            "size_init_min 与 ball_stability_init 不匹配：7 天后可释放补充 {first_supplement:.4} \
             低于 min_water_threshold {}，新球会成为死球",
            config.min_water_threshold
        )));
    }
    if config.start_dedupe_threshold < 0.0 || config.start_dedupe_threshold > 1.0 {
        return Err(ConfigError::Validation(format!(
            "start_dedupe_threshold 必须在 [0,1] 范围内（0 = 关闭去重），当前: {}",
            config.start_dedupe_threshold
        )));
    }
    if config.total_water_budget <= 0.0 {
        return Err(ConfigError::Validation(
            "total_water_budget 必须 > 0".into(),
        ));
    }
    if config.supplement_ratio < 0.0 || config.supplement_ratio > 1.0 {
        return Err(ConfigError::Validation(format!(
            "supplement_ratio 必须在 [0,1] 范围内，当前: {}",
            config.supplement_ratio
        )));
    }
    if config.base_loss <= 0.0 || config.base_loss >= 1.0 {
        return Err(ConfigError::Validation(format!(
            "base_loss 必须在 (0,1) 范围内，当前: {}",
            config.base_loss
        )));
    }
    if config.loss_pipe_factor < 0.0 {
        return Err(ConfigError::Validation(format!(
            "loss_pipe_factor 必须 >= 0，当前: {}",
            config.loss_pipe_factor
        )));
    }
    if config.loss_max <= 0.0 || config.loss_max >= 1.0 {
        return Err(ConfigError::Validation(format!(
            "loss_max 必须在 (0,1) 范围内，当前: {}",
            config.loss_max
        )));
    }
    // base_loss + base_loss × loss_pipe_factor 必须 < 1.0，否则 loss_max 形同虚设
    if config.base_loss * (1.0 + config.loss_pipe_factor) >= 1.0 {
        return Err(ConfigError::Validation(format!(
            "base_loss × (1 + loss_pipe_factor) = {} 必须 < 1.0",
            config.base_loss * (1.0 + config.loss_pipe_factor)
        )));
    }
    if config.min_water_threshold < 0.0 {
        return Err(ConfigError::Validation(
            "min_water_threshold 必须 >= 0".into(),
        ));
    }
    if !(0.0..=1.0).contains(&config.strengthen_eligibility_threshold) {
        return Err(ConfigError::Validation(
            "strengthen_eligibility_threshold 必须在 [0, 1] 内（语义相似度阈值）".into(),
        ));
    }
    if !(0.0..=1.0).contains(&config.min_strengthen_value) {
        return Err(ConfigError::Validation(
            "min_strengthen_value 必须在 [0, 1] 内（相对 base_reinforcement 的比例）".into(),
        ));
    }
    if config.base_reinforcement < 0.0 {
        return Err(ConfigError::Validation(
            "base_reinforcement 必须 >= 0".into(),
        ));
    }
    if config.supplement_reinforce_ratio < 0.0 {
        return Err(ConfigError::Validation(
            "supplement_reinforce_ratio 必须 >= 0".into(),
        ));
    }
    if config.min_reinforcement_threshold < 0.0 {
        return Err(ConfigError::Validation(
            "min_reinforcement_threshold 必须 >= 0".into(),
        ));
    }
    if config.pipe_strengthen_factor < 0.0 {
        return Err(ConfigError::Validation(
            "pipe_strengthen_factor 必须 >= 0".into(),
        ));
    }
    if config.min_pipe_reinforce_threshold < 0.0 {
        return Err(ConfigError::Validation(
            "min_pipe_reinforce_threshold 必须 >= 0".into(),
        ));
    }
    if config.token_budget == 0 {
        return Err(ConfigError::Validation(
            "token_budget 必须 > 0".into(),
        ));
    }
    if config.max_balls_per_inject == 0 {
        return Err(ConfigError::Validation(
            "max_balls_per_inject 必须 > 0".into(),
        ));
    }
    // 条目 8.3：归属阈值必须是 (0, 1]。0 会让所有候选都归属（等于从不新建球），
    // 1 会让任何候选都无法归属（等于每句都建新球），两端都是坏配置。
    if !(config.judge_belong_threshold > 0.0 && config.judge_belong_threshold <= 1.0) {
        return Err(ConfigError::Validation(format!(
            "judge_belong_threshold 必须在 (0,1] 范围内，当前: {}",
            config.judge_belong_threshold
        )));
    }
    if config.render_clear_threshold < 0.0 || config.render_clear_threshold > 1.0 {
        return Err(ConfigError::Validation(format!(
            "render_clear_threshold 必须在 [0,1] 范围内，当前: {}",
            config.render_clear_threshold
        )));
    }
    if config.impression_threshold < 0.0 || config.impression_threshold > 1.0 {
        return Err(ConfigError::Validation(format!(
            "impression_threshold 必须在 [0,1] 范围内，当前: {}",
            config.impression_threshold
        )));
    }
    if config.impression_threshold > config.render_clear_threshold {
        return Err(ConfigError::Validation(format!(
            "impression_threshold ({}) 必须 <= render_clear_threshold ({})",
            config.impression_threshold, config.render_clear_threshold
        )));
    }
    // 渲染四档必须单调：印象球下限 ≤ 浅印象 ≤ 中印象 ≤ 深印象 ≤ 清晰
    if !(config.impression_threshold <= config.render_impression_threshold
        && config.render_impression_threshold <= config.render_deep_impression_threshold
        && config.render_deep_impression_threshold <= config.render_clear_threshold)
    {
        return Err(ConfigError::Validation(format!(
            "渲染档位必须单调递增：impression({}) ≤ render_impression({}) ≤ render_deep({}) ≤ clear({})",
            config.impression_threshold,
            config.render_impression_threshold,
            config.render_deep_impression_threshold,
            config.render_clear_threshold
        )));
    }
    // 补充阈值必须高于起始阈值，否则“够格补充的球”早就被选成起始球了
    if config.supplement_threshold <= config.start_ball_threshold
        || config.supplement_threshold >= 1.0
    {
        return Err(ConfigError::Validation(format!(
            "supplement_threshold ({}) 必须在 (start_ball_threshold={}, 1.0) 内",
            config.supplement_threshold, config.start_ball_threshold
        )));
    }
    if !(0.0..=0.3).contains(&config.flow_context_blend_alpha) {
        return Err(ConfigError::Validation(format!(
            "flow_context_blend_alpha 必须在 [0, 0.3] 内（原始查询至少占 70%），当前: {}",
            config.flow_context_blend_alpha
        )));
    }
    if config.sort_exponent_b < 0.0 {
        return Err(ConfigError::Validation(
            "sort_exponent_b 必须 >= 0".into(),
        ));
    }
    if config.tokens_per_size <= 0.0 {
        return Err(ConfigError::Validation(
            "tokens_per_size 必须 > 0".into(),
        ));
    }
    if config.size_saturation_gamma < 0.0 {
        return Err(ConfigError::Validation(
            "size_saturation_gamma 必须 >= 0".into(),
        ));
    }
    validate_merge(&config.merge)?;
    validate_split(&config.split)?;
    validate_consolidation(&config.consolidation)?;
    Ok(())
}

/// 离线巩固调度校验
fn validate_consolidation(c: &ConsolidationConfig) -> Result<(), ConfigError> {
    // 间隔太短会让图在短时间内剧烈变形，观测上看不出是哪个参数造成的
    if c.enabled && c.interval_secs < 60 {
        return Err(ConfigError::Validation(format!(
            "consolidation.interval_secs 必须 >= 60（当前 {}）：太频繁会让图剧烈变形",
            c.interval_secs
        )));
    }
    // 空闲阈值必须小于间隔，否则每轮都会因为「上一轮刚跑完」而被判为不空闲
    if c.idle_secs >= c.interval_secs {
        return Err(ConfigError::Validation(format!(
            "consolidation.idle_secs ({}) 必须 < interval_secs ({})",
            c.idle_secs, c.interval_secs
        )));
    }
    if c.max_profiles_per_round == 0 {
        return Err(ConfigError::Validation(
            "consolidation.max_profiles_per_round 必须 > 0".into(),
        ));
    }
    Ok(())
}

/// 球分裂配置校验（`docs/01` 条目 63）
fn validate_split(s: &SplitConfig) -> Result<(), ConfigError> {
    if !s.cohesion_threshold.is_finite() || !(0.0..=1.0).contains(&s.cohesion_threshold) {
        return Err(ConfigError::Validation(format!(
            "split.cohesion_threshold 必须在 [0,1] 内，当前: {}",
            s.cohesion_threshold
        )));
    }
    if !s.cluster_threshold.is_finite() || !(0.0..=1.0).contains(&s.cluster_threshold) {
        return Err(ConfigError::Validation(format!(
            "split.cluster_threshold 必须在 [0,1] 内，当前: {}",
            s.cluster_threshold
        )));
    }
    // 聚类阈值必须严格大于内聚度阈值，否则「判为不集中」的球
    // 聚出来还是一组，自相矛盾：判据说该拆、聚类说拆不开。
    if s.cluster_threshold <= s.cohesion_threshold {
        return Err(ConfigError::Validation(format!(
            "split.cluster_threshold ({}) 必须 > split.cohesion_threshold ({})",
            s.cluster_threshold, s.cohesion_threshold
        )));
    }
    // 一条内容谈不上「两两平均余弦」，至少两条
    if s.min_contents < 2 {
        return Err(ConfigError::Validation(format!(
            "split.min_contents 必须 >= 2，当前: {}",
            s.min_contents
        )));
    }
    if s.max_balls == 0 {
        return Err(ConfigError::Validation(
            "split.max_balls 必须 > 0".into(),
        ));
    }
    if s.max_splits == 0 {
        return Err(ConfigError::Validation(
            "split.max_splits 必须 > 0".into(),
        ));
    }
    Ok(())
}

/// 球合并配置校验（`docs/13-球合并机制.md` §4、§5）
fn validate_merge(m: &MergeConfig) -> Result<(), ConfigError> {
    // 0.8 是硬下限：实测语义反转（喜欢/不喜欢）余弦 0.828，
    // 阈值低于它必然把否定句合并掉，这类错误静默且不可逆。
    const MIN_THRESHOLD: f64 = 0.80;

    for (name, value) in [
        ("merge.write_threshold", m.write_threshold),
        ("merge.offline_threshold", m.offline_threshold),
    ] {
        if !value.is_finite() || !(MIN_THRESHOLD..=1.0).contains(&value) {
            return Err(ConfigError::Validation(format!(
                "{name} 必须在 [{MIN_THRESHOLD}, 1.0] 内（低于 {MIN_THRESHOLD} 会把语义反转当成重复记忆合并），当前: {value}"
            )));
        }
    }
    // 写入端应更严格：它直接决定新记忆是否被吞掉，而离线合并有 dry_run 与批次上限
    if m.write_threshold < m.offline_threshold {
        return Err(ConfigError::Validation(format!(
            "merge.write_threshold ({}) 必须 >= merge.offline_threshold ({})",
            m.write_threshold, m.offline_threshold
        )));
    }
    if m.write_top_k == 0 {
        return Err(ConfigError::Validation(
            "merge.write_top_k 必须 > 0".into(),
        ));
    }
    if m.offline_max_balls == 0 {
        return Err(ConfigError::Validation(
            "merge.offline_max_balls 必须 > 0".into(),
        ));
    }
    if m.offline_neighbor_k == 0 {
        return Err(ConfigError::Validation(
            "merge.offline_neighbor_k 必须 > 0".into(),
        ));
    }
    if m.offline_max_merges == 0 {
        return Err(ConfigError::Validation(
            "merge.offline_max_merges 必须 > 0".into(),
        ));
    }
    Ok(())
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 合法 TOML 内容
    const VALID_TOML: &str = r#"
max_flow_depth = 5
max_lit_ball_count = 50
start_top_n = 3
start_ball_threshold = 0.3
start_ball_relative_threshold = 0.85
# 起始球去重：与已选起始球余弦 >= 此值则跳过（0 = 关闭）
# 实测副本 0.969、口语/书面同义 0.976，但语义反转（喜欢/不喜欢）也有 0.828，
# 因此只能卡在 0.95 附近：只去肉眼可辨的同一句，同义改写交给离线合并
start_dedupe_threshold = 0.95
total_water_budget = 1.0
supplement_ratio = 0.2
base_loss = 0.2
loss_pipe_factor = 0.8
loss_max = 0.8
min_water_threshold = 0.01
strengthen_eligibility_threshold = 0.6
min_strengthen_value = 0.05
base_reinforcement = 0.1
supplement_reinforce_ratio = 0.5
min_reinforcement_threshold = 0.001
pipe_strengthen_factor = 0.05
min_pipe_reinforce_threshold = 0.01
injection_mode = "Token"
supplement_threshold = 0.45
split_mode = "Weighted"
max_supplement_ratio = 2.0
discount_per_hop = 0.1
min_discount = 0.5
chars_per_token = 4
pipe_thickness_ceiling = 1.0
# embedding_dim 省略时以模型实际输出为准
embedding_model_path = "models/infinilabs/pizza-embed-zh-small-v1/onnx/model.onnx"
embedding_tokenizer_path = "models/infinilabs/pizza-embed-zh-small-v1/tokenizer.json"
token_budget = 2048
max_balls_per_inject = 10
judge_backend = "Rule"
judge_belong_threshold = 0.90
render_clear_threshold = 0.7
render_deep_impression_threshold = 0.6
render_impression_threshold = 0.5
impression_threshold = 0.3
"#;

    #[test]
    fn default_config_is_valid() {
        let config = Config::default();
        assert!(validate_config(&config).is_ok());
    }

    // ---------- 球合并配置（docs/13 §4、§5）----------

    #[test]
    fn merge_defaults_match_design() {
        let m = Config::default().merge;
        assert!(m.write_enabled && m.offline_enabled);
        assert_eq!(m.write_threshold, 0.90);
        assert_eq!(m.offline_threshold, 0.88);
        // 写入端必须比离线更严格
        assert!(m.write_threshold >= m.offline_threshold);
        assert!(!m.merge_archived);
        assert!(!m.dry_run);
    }

    #[test]
    fn merge_threshold_below_semantic_reversal_is_rejected() {
        // 语义反转实测余弦 0.828：阈值低于 0.80 必然把否定句合并掉
        let mut config = Config::default();
        config.merge.offline_threshold = 0.5;
        config.merge.write_threshold = 0.5;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn merge_write_threshold_must_not_be_looser_than_offline() {
        let mut config = Config::default();
        config.merge.write_threshold = 0.85;
        config.merge.offline_threshold = 0.90;
        assert!(
            validate_config(&config).is_err(),
            "写入端比离线松，等于新记忆更容易被吞掉"
        );
    }

    #[test]
    fn merge_zero_limits_are_rejected() {
        for mutate in [
            (|c: &mut Config| c.merge.write_top_k = 0) as fn(&mut Config),
            |c: &mut Config| c.merge.offline_max_balls = 0,
            |c: &mut Config| c.merge.offline_max_merges = 0,
        ] {
            let mut config = Config::default();
            mutate(&mut config);
            assert!(validate_config(&config).is_err());
        }
    }

    #[test]
    fn merge_section_parses_from_toml() {
        let toml = format!(
            "{VALID_TOML}
[merge]
write_threshold = 0.91
offline_threshold = 0.87
dry_run = true
"
        );
        let config: Config = toml::from_str(&toml).unwrap();
        assert_eq!(config.merge.write_threshold, 0.91);
        assert_eq!(config.merge.offline_threshold, 0.87);
        assert!(config.merge.dry_run);
        // 段内未写的字段回落到默认
        assert_eq!(config.merge.write_top_k, MergeConfig::default().write_top_k);
    }

    #[test]
    fn split_section_parses_from_toml() {
        let toml = format!(
            "{VALID_TOML}
[split]
cohesion_threshold = 0.55
min_contents = 4
cluster_threshold = 0.8
dry_run = true
"
        );
        let config: Config = toml::from_str(&toml).unwrap();
        assert_eq!(config.split.cohesion_threshold, 0.55);
        assert_eq!(config.split.min_contents, 4);
        assert_eq!(config.split.cluster_threshold, 0.8);
        assert!(config.split.dry_run);
        // 段内未写的字段回落到默认
        assert_eq!(config.split.max_splits, SplitConfig::default().max_splits);
    }

    #[test]
    fn split_cluster_threshold_must_exceed_cohesion() {
        let mut config = Config::default();
        config.split.cohesion_threshold = 0.8;
        config.split.cluster_threshold = 0.75;
        let err = validate_config(&config).unwrap_err().to_string();
        assert!(err.contains("cluster_threshold"), "报错要指向具体字段：{err}");
    }

    #[test]
    fn split_min_contents_must_be_at_least_two() {
        let mut config = Config::default();
        config.split.min_contents = 1;
        assert!(validate_config(&config).is_err(), "一条内容谈不上两两平均");
    }

    #[test]
    fn split_zero_limits_are_rejected() {
        for mutate in [
            (|c: &mut Config| c.split.max_balls = 0) as fn(&mut Config),
            |c: &mut Config| c.split.max_splits = 0,
        ] {
            let mut config = Config::default();
            mutate(&mut config);
            assert!(validate_config(&config).is_err());
        }
    }

    #[test]
    fn consolidation_section_parses_from_toml() {
        let toml = format!(
            "{VALID_TOML}
[consolidation]
enabled = true
interval_secs = 1800
idle_secs = 120
max_profiles_per_round = 4
"
        );
        let config: Config = toml::from_str(&toml).unwrap();
        assert!(config.consolidation.enabled);
        assert_eq!(config.consolidation.interval_secs, 1800);
        assert_eq!(config.consolidation.idle_secs, 120);
        assert_eq!(config.consolidation.max_profiles_per_round, 4);
    }

    #[test]
    fn consolidation_defaults_are_disabled() {
        // profile 数 = 样本数，默认开着会把评测拖慢
        assert!(!Config::default().consolidation.enabled);
    }

    #[test]
    fn consolidation_idle_must_be_less_than_interval() {
        let mut config = Config::default();
        config.consolidation.enabled = true;
        config.consolidation.interval_secs = 300;
        config.consolidation.idle_secs = 300;
        assert!(validate_config(&config).is_err(), "空闲阈值必须小于间隔");
    }

    #[test]
    fn consolidation_interval_floor_is_60s() {
        let mut config = Config::default();
        config.consolidation.enabled = true;
        config.consolidation.interval_secs = 10;
        config.consolidation.idle_secs = 5;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn parse_valid_toml() {
        let config: Config = toml::from_str(VALID_TOML).unwrap();
        assert_eq!(config.max_flow_depth, 5);
        assert_eq!(config.token_budget, 2048);
    }

    #[test]
    fn config_manager_from_file() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), VALID_TOML).unwrap();
        let mgr = ConfigManager::from_file(tmp.path()).unwrap();
        let snap = mgr.snapshot();
        assert_eq!(snap.max_flow_depth, 5);
    }

    #[test]
    fn config_manager_default_fallback() {
        let mgr = ConfigManager::from_file_or_default(Path::new("/nonexistent/config.toml"))
            .unwrap();
        let snap = mgr.snapshot();
        assert_eq!(snap.max_flow_depth, Config::default().max_flow_depth);
    }

    #[test]
    fn hot_reload_updates_snapshot() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), VALID_TOML).unwrap();
        let mgr = ConfigManager::from_file(tmp.path()).unwrap();

        let snap1 = mgr.snapshot();
        assert_eq!(snap1.max_flow_depth, 5);

        // 修改文件
        let modified = VALID_TOML.replace("max_flow_depth = 5", "max_flow_depth = 3");
        std::fs::write(tmp.path(), modified).unwrap();
        mgr.reload(tmp.path()).unwrap();

        let snap2 = mgr.snapshot();
        assert_eq!(snap2.max_flow_depth, 3);
    }

    #[test]
    fn hot_update_backs_up_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, VALID_TOML).unwrap();
        let mgr = ConfigManager::from_file(&path).unwrap();

        let mut next = (*mgr.snapshot()).clone();
        next.max_flow_depth = 3;
        mgr.update(next).unwrap();

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let reparsed: Config = toml::from_str(&rewritten).unwrap();
        assert_eq!(reparsed.max_flow_depth, 3, "原文件应被新配置覆盖");

        let baks: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".bak"))
            .collect();
        assert_eq!(baks.len(), 1, "应恰好一个备份");
        let body = std::fs::read_to_string(baks[0].path()).unwrap();
        assert!(body.contains("max_flow_depth = 5"), "备份应是旧配置");
    }

    #[test]
    fn hot_update_without_file_only_updates_memory() {
        let mgr = ConfigManager::with_default();
        let mut next = (*mgr.snapshot()).clone();
        next.max_flow_depth = 3;
        mgr.update(next).unwrap();
        assert_eq!(mgr.snapshot().max_flow_depth, 3);
    }

    #[test]
    fn backup_names_do_not_collide_within_same_second() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, VALID_TOML).unwrap();
        let mgr = ConfigManager::from_file(&path).unwrap();
        for depth in [3usize, 4, 5] {
            let mut next = (*mgr.snapshot()).clone();
            next.max_flow_depth = depth;
            mgr.update(next).unwrap();
        }
        let count = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".bak"))
            .count();
        assert_eq!(count, 3, "三次更新应产生三个不冲突的备份");
    }

    #[test]
    fn hot_reload_rejects_invalid() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), VALID_TOML).unwrap();
        let mgr = ConfigManager::from_file(tmp.path()).unwrap();

        // 写入非法配置
        let invalid = VALID_TOML.replace("max_flow_depth = 5", "max_flow_depth = 0");
        std::fs::write(tmp.path(), invalid).unwrap();
        let result = mgr.reload(tmp.path());
        assert!(result.is_err());

        // 快照不变
        let snap = mgr.snapshot();
        assert_eq!(snap.max_flow_depth, 5);
    }

    #[test]
    fn validate_rejects_zero_max_flow_depth() {
        let config = Config {
            max_flow_depth: 0,
            ..Config::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn validate_rejects_invalid_threshold() {
        let config = Config {
            start_ball_threshold: 1.5,
            ..Config::default()
        };
        assert!(validate_config(&config).is_err());
    }

    /// 条目 8「除零防御」：threshold=0 必须在 init 阶段就被拒
    ///
    /// threshold=0 等于「任何球都是起始球」，包括与输入余弦为 0 的球。
    /// 这会让注水分配的 Σcos 可能为 0，而 0 余弦的起点与输入毫无关系——
    /// 它属于「无球超阈值」，不该被当成「有起点」去扩散。
    #[test]
    fn validate_rejects_zero_start_ball_threshold() {
        let config = Config {
            start_ball_threshold: 0.0,
            supplement_threshold: 0.5,
            ..Config::default()
        };
        assert!(
            validate_config(&config).is_err(),
            "start_ball_threshold = 0 应被拒绝，否则会掉进除零边界"
        );
    }

    #[test]
    fn validate_rejects_impression_gt_clear() {
        let config = Config {
            impression_threshold: 0.9,
            render_clear_threshold: 0.5,
            ..Config::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn validate_rejects_invalid_loss_config() {
        let config = Config {
            base_loss: 0.9,
            loss_pipe_factor: 1.0,
            ..Config::default()
        };
        // base_loss * (1 + loss_pipe_factor) = 0.9 * 2.0 = 1.8 >= 1.0
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn validate_rejects_zero_injection_budget() {
        let config = Config {
            token_budget: 0,
            ..Config::default()
        };
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn config_manager_update() {
        let mgr = ConfigManager::with_default();
        let new_config = Config {
            max_flow_depth: 7,
            ..Config::default()
        };
        mgr.update(new_config).unwrap();
        assert_eq!(mgr.snapshot().max_flow_depth, 7);
    }
}
