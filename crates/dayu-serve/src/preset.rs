//! 预设 → 实际运行参数
//!
//! 预设只提供「常用默认值」，任何单项参数都能覆盖它。
//! 覆盖顺序：命令行单项 > 预设 > 硬编码默认值。

use std::net::SocketAddr;
use std::path::PathBuf;

use crate::cli::{Args, Preset};

/// 解析后的运行参数
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub config: PathBuf,
    pub store_dir: PathBuf,
    pub listen: SocketAddr,
    /// 是否加单实例锁
    pub single_instance: bool,
    /// 是否提供前端资源
    pub frontend: bool,
}

impl Preset {
    /// 预设自带的默认值
    fn defaults(self) -> Resolved {
        let (listen, single_instance, frontend) = match self {
            // 评测会并行起多个实例，端口必须由内核分配，且不能加锁
            Self::Eval => ("127.0.0.1:0", false, false),
            // 可视化是单人本地工具，固定端口便于收藏，且不该起两份
            Self::Visual => ("127.0.0.1:7788", true, true),
            // 长期服务同上，但不需要前端
            Self::Serve => ("127.0.0.1:7788", true, false),
        };
        Resolved {
            // 可视化与长期服务用 visual.toml：它 `_base` 到 default.toml，
            // 只覆盖「连哪个嵌入服务」四行。评测用纯 default.toml，
            // 因为评测脚本会自己指定后端与模型，不该被可视化配置干扰。
            config: match self {
                Self::Eval => PathBuf::from("config/default.toml"),
                Self::Visual | Self::Serve => PathBuf::from("config/visual.toml"),
            },
            store_dir: PathBuf::from("out/serve-store"),
            listen: listen
                .parse()
                .expect("预设端口常量必须合法"),
            single_instance,
            frontend,
        }
    }
}

/// 把命令行参数合并到预设上
pub fn resolve(args: &Args) -> anyhow::Result<Resolved> {
    let mut r = args.preset.defaults();

    if let Some(p) = &args.config {
        r.config = p.clone();
    }
    if let Some(p) = &args.store_dir {
        r.store_dir = p.clone();
    }
    if let Some(s) = &args.listen {
        r.listen = s
            .parse()
            .map_err(|_| anyhow::anyhow!("非法监听地址：{s}"))?;
    }
    // 显式开关只做「加法」：预设已开启时无法用 `--no-xxx` 关掉，
    // 所以这里只处理「显式开启」的情形。
    if args.single_instance {
        r.single_instance = true;
    }
    if args.no_frontend {
        r.frontend = false;
    }

    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(preset: Preset) -> Args {
        Args {
            preset,
            config: None,
            store_dir: None,
            listen: None,
            link_weight: "0.8".into(),
            single_instance: false,
            no_frontend: false,
        }
    }

    #[test]
    fn eval_preset_uses_ephemeral_port_and_no_lock() {
        let r = resolve(&args(Preset::Eval)).unwrap();
        assert_eq!(r.listen.port(), 0);
        assert!(!r.single_instance);
        assert!(!r.frontend);
    }

    #[test]
    fn visual_preset_uses_fixed_port_and_frontend() {
        let r = resolve(&args(Preset::Visual)).unwrap();
        assert_eq!(r.listen.port(), 7788);
        assert!(r.single_instance);
        assert!(r.frontend);
    }

    #[test]
    fn cli_overrides_preset() {
        let mut a = args(Preset::Visual);
        a.listen = Some("127.0.0.1:9000".into());
        a.store_dir = Some(PathBuf::from("/tmp/x"));
        let r = resolve(&a).unwrap();
        assert_eq!(r.listen.port(), 9000);
        assert_eq!(r.store_dir, PathBuf::from("/tmp/x"));
        // 未被覆盖的项仍取预设
        assert!(r.single_instance);
    }

    #[test]
    fn invalid_listen_is_rejected() {
        let mut a = args(Preset::Eval);
        a.listen = Some("not-an-addr".into());
        assert!(resolve(&a).is_err());
    }
}
