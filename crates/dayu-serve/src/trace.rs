//! 流动轨迹：记录「为什么注入了这几个球」
//!
//! 一次 recall 的完整过程是：起始球 → 水沿管道扩散 → 点亮一串球 → 结算 → 注入。
//! 只报注入结果的话，「为什么是这几个」永远不可解释——
//! 调试参数、对比实验、给人看「联想长什么样」都缺不了中间过程。
//!
//! 存储策略：内存环形保留最近 N 轮 + 异步落盘 JSONL。
//! 环形保证不会 OOM，JSONL 保证进程重启后还能查历史。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;

use dayu_domain::types::LitBall;
use serde::{Deserialize, Serialize};

/// 内存里保留的轮数
const RING_CAPACITY: usize = 100;

/// 一条点亮记录（对外 JSON 用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LitRecord {
    pub ball_id: String,
    /// 到达时水量
    pub water: f64,
    /// 该球产生的补充量
    pub supplement: f64,
    /// 跳数
    pub depth: usize,
    /// 从哪条管道来（起始球为 null）
    pub via_pipe: Option<u64>,
}

/// 一次召回的完整轨迹
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivationTrace {
    pub request_id: String,
    pub query: String,
    /// 起始球（跳数 0）
    pub start_balls: Vec<String>,
    /// 全部点亮球，按到达顺序
    pub lit_balls: Vec<LitRecord>,
    /// 被注入的球（去重后，按注入顺序）
    pub injected: Vec<String>,
    /// 跳数分布：`{0: 3, 1: 5, 2: 2}`
    pub depth_histogram: std::collections::BTreeMap<usize, usize>,
    /// 最大跳数
    pub max_depth: usize,
    pub elapsed_ms: u64,
}

impl ActivationTrace {
    /// 从召回结果构造轨迹
    pub fn build(
        request_id: impl Into<String>,
        query: impl Into<String>,
        lit_balls: &[LitBall],
        injected: Vec<String>,
        elapsed_ms: u64,
    ) -> Self {
        let mut histogram = std::collections::BTreeMap::new();
        let mut max_depth = 0;
        let records: Vec<LitRecord> = lit_balls
            .iter()
            .map(|l| {
                *histogram.entry(l.depth).or_insert(0) += 1;
                max_depth = max_depth.max(l.depth);
                LitRecord {
                    ball_id: crate::api::dto::encode_ball_id(l.ball_id),
                    water: l.water,
                    supplement: l.supplement,
                    depth: l.depth,
                    via_pipe: l.via_pipe.map(|p| p.0),
                }
            })
            .collect();

        let start_balls = records
            .iter()
            .filter(|r| r.depth == 0)
            .map(|r| r.ball_id.clone())
            .collect();

        Self {
            request_id: request_id.into(),
            query: query.into(),
            start_balls,
            lit_balls: records,
            injected,
            depth_histogram: histogram,
            max_depth,
            elapsed_ms,
        }
    }
}

/// 轨迹存储：内存环形 + 可选落盘
pub struct TraceStore {
    ring: Mutex<VecDeque<ActivationTrace>>,
    /// `None` = 不落盘（评测场景不需要历史）
    path: Option<PathBuf>,
}

impl TraceStore {
    /// 只在内存里保留
    pub fn in_memory() -> Self {
        Self {
            ring: Mutex::new(VecDeque::with_capacity(RING_CAPACITY)),
            path: None,
        }
    }

    /// 内存 + 落盘
    pub fn with_file(path: impl Into<PathBuf>) -> Self {
        Self {
            ring: Mutex::new(VecDeque::with_capacity(RING_CAPACITY)),
            path: Some(path.into()),
        }
    }

    /// 记录一条轨迹
    ///
    /// 落盘失败只记 warn，不影响请求——轨迹是可观测的辅助，
    /// 不能因为磁盘满就让召回失败。
    pub fn record(&self, trace: ActivationTrace) {
        if let Some(path) = &self.path
            && let Err(e) = append_jsonl(path, &trace)
        {
            tracing::warn!(error = %e, "轨迹落盘失败");
        }
        if let Ok(mut ring) = self.ring.lock() {
            if ring.len() == RING_CAPACITY {
                ring.pop_front();
            }
            ring.push_back(trace);
        }
    }

    /// 按 request_id 查轨迹
    pub fn get(&self, request_id: &str) -> Option<ActivationTrace> {
        self.ring
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|t| t.request_id == request_id)
            .cloned()
    }

    /// 最近 N 条（新的在前）
    pub fn recent(&self, n: usize) -> Vec<ActivationTrace> {
        let Ok(ring) = self.ring.lock() else {
            return Vec::new();
        };
        ring.iter().rev().take(n).cloned().collect()
    }
}

fn append_jsonl(path: &PathBuf, trace: &ActivationTrace) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    serde_json::to_writer(&mut f, trace)?;
    f.write_all(b"\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_domain::types::{BallId, PipeId};

    fn lit(id: u64, depth: usize, water: f64) -> LitBall {
        LitBall {
            ball_id: BallId(id),
            water,
            supplement: 0.0,
            depth,
            via_pipe: if depth == 0 { None } else { Some(PipeId(99)) },
        }
    }

    #[test]
    fn trace_splits_start_balls_and_histogram() {
        let balls = vec![lit(1, 0, 1.0), lit(2, 1, 0.5), lit(3, 1, 0.4), lit(4, 2, 0.2)];
        let t = ActivationTrace::build("req1", "q", &balls, vec!["ball_1".into()], 7);
        assert_eq!(t.start_balls, vec!["ball_1"]);
        assert_eq!(t.lit_balls.len(), 4);
        assert_eq!(t.depth_histogram.get(&0), Some(&1));
        assert_eq!(t.depth_histogram.get(&1), Some(&2));
        assert_eq!(t.depth_histogram.get(&2), Some(&1));
        assert_eq!(t.max_depth, 2);
        assert_eq!(t.elapsed_ms, 7);
    }

    #[test]
    fn ring_evicts_oldest() {
        let store = TraceStore::in_memory();
        for i in 0..(RING_CAPACITY + 5) {
            store.record(ActivationTrace::build(
                format!("req{i}"),
                "q",
                &[],
                Vec::new(),
                0,
            ));
        }
        // 最老的 5 条被挤掉
        assert!(store.get("req0").is_none());
        assert!(store.get("req4").is_none());
        assert!(store.get("req5").is_some());
        assert!(store.get(&format!("req{}", RING_CAPACITY + 4)).is_some());
    }

    #[test]
    fn recent_returns_newest_first() {
        let store = TraceStore::in_memory();
        for i in 0..3 {
            store.record(ActivationTrace::build(
                format!("r{i}"),
                "q",
                &[],
                Vec::new(),
                0,
            ));
        }
        let recent = store.recent(2);
        assert_eq!(recent[0].request_id, "r2");
        assert_eq!(recent[1].request_id, "r1");
    }

    #[test]
    fn file_backed_store_writes_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("traces.jsonl");
        let store = TraceStore::with_file(&path);
        store.record(ActivationTrace::build(
            "reqA",
            "查询",
            &[lit(1, 0, 1.0)],
            vec!["ball_1".into()],
            3,
        ));
        store.record(ActivationTrace::build("reqB", "查询2", &[], Vec::new(), 4));

        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "每条轨迹一行");
        assert!(lines[0].contains("reqA"));
        assert!(lines[1].contains("reqB"));
    }
}
