//! 命令行参数
//!
//! 参数分两层：`--preset` 给出常用组合，单项 `--xxx` 覆盖预设。
//! 这样评测脚本只需要 `--preset eval`，可视化只需要 `--preset visual`，
//! 不必记一串参数。

use std::path::PathBuf;

use clap::{Parser, ValueEnum};

/// 运行模式预设
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Preset {
    /// 评测：内核分配端口、无单实例锁、不提供前端
    Eval,
    /// 可视化：固定端口 7788、单实例锁、嵌入前端
    Visual,
    /// 长期服务：固定端口 7788、单实例锁、不提供前端
    Serve,
}

#[derive(Parser, Debug)]
#[command(name = "dayu-mem-serve", about = "大禹水利记忆网络 HTTP 服务")]
pub struct Args {
    /// 运行模式预设
    #[arg(long, value_enum, default_value = "eval")]
    pub preset: Preset,

    /// 配置文件路径（toml）
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// 每个 profile 的数据库文件存放目录
    #[arg(long)]
    pub store_dir: Option<PathBuf>,

    /// 监听地址，端口 0 表示由内核分配
    #[arg(long)]
    pub listen: Option<String>,

    /// 同会话相邻回合的管道粗细；`off` 关闭连边（纯余弦 Top-N 对照组）
    ///
    /// 0.8 而非 0.5：阻力 `1/(1+w)` 在 w=0.5 时是 0.667，而单球水量
    /// `budget/起始球数` 只有 0.83，水过不了第一跳。0.8 时阻力 0.556、
    /// 损失 0.36，剩余 0.53 > 0.556 才勉强通过。详见
    /// `test/out/flow-threshold-diagnosis.md`。
    #[arg(long, default_value = "0.8")]
    pub link_weight: String,

    /// 强制单实例锁（预设已包含，显式开启可覆盖）
    #[arg(long)]
    pub single_instance: bool,

    /// 强制不提供前端（预设已包含，显式开启可覆盖）
    #[arg(long)]
    pub no_frontend: bool,

    /// 日志目录；相对路径基于安装根目录（`config.toml` 所在目录）
    ///
    /// 不传则用配置文件里的 `log_dir`，再没有就是 `logs`。
    #[arg(long)]
    pub log_dir: Option<PathBuf>,

    /// 日志级别（`info` / `debug` / `info,dayu_flow=debug` 这类 EnvFilter 语法）
    ///
    /// 不传则用配置文件里的 `log_level`。
    #[arg(long)]
    pub log_level: Option<String>,
}

/// 解析管道粗细
///
/// `off` / `none` / `0` 都表示不连边——评测需要「纯余弦 Top-N」对照组。
pub fn parse_link_weight(raw: &str) -> anyhow::Result<Option<f64>> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none") || s == "0" {
        return Ok(None);
    }
    let w: f64 = s
        .parse()
        .map_err(|_| anyhow::anyhow!("link_weight 非法：{raw}（取值 0–1 或 off）"))?;
    if !(0.0..=1.0).contains(&w) {
        anyhow::bail!("link_weight 必须在 0–1 之间，实际 {w}");
    }
    Ok(Some(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_weight_accepts_off_and_range() {
        assert_eq!(parse_link_weight("off").unwrap(), None);
        assert_eq!(parse_link_weight("0").unwrap(), None);
        assert_eq!(parse_link_weight("0.5").unwrap(), Some(0.5));
        assert!(parse_link_weight("1.5").is_err());
        assert!(parse_link_weight("abc").is_err());
    }

    #[test]
    fn preset_parses_from_str() {
        assert_eq!(Preset::from_str("eval", true).unwrap(), Preset::Eval);
        assert_eq!(Preset::from_str("visual", true).unwrap(), Preset::Visual);
        assert_eq!(Preset::from_str("serve", true).unwrap(), Preset::Serve);
        assert!(Preset::from_str("nope", true).is_err());
    }
}
