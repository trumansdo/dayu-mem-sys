//! `TriviumStorage::commit` 写入吞吐基线
//!
//! 用于对比「逐条 upsert」与「TxBuilder 批量提交」的差异。
//!
//! ```powershell
//! cargo run --release -p dayu-storage --example commit_bench
//! ```

use dayu_domain::traits::StorageBackend;
use dayu_domain::types::*;
use dayu_storage::TriviumStorage;
use std::time::Instant;

const DIM: usize = 1024;
const N: u64 = 2000;

fn make_ball(id: u64, now: chrono::DateTime<chrono::Utc>) -> Ball {
    let mut embedding = vec![0.0f32; DIM];
    embedding[(id as usize) % DIM] = 1.0;
    Ball {
        id: BallId(id),
        embedding,
        ball_stored_size: 1.0,
        ball_size_ceiling: 10.0,
        content_list: vec![Content {
            id: ContentId(id),
            text: format!("球 {id} 的内容"),
            encoding: ContentEncoding::Raw,
            source: TurnId(String::new()),
            injected_count: 0,
            status: ContentStatus::Active,
            created_at: Some(now),
        }],
        content_list_max: 5,
        last_watered: now,
        ball_stability: 1.0,
        lit_count: 0,
        status: BallStatus::Active,
        domain: None,
        created_at: now,
        schema_version: 1,
        revision: 0,
    }
}

fn make_pipe(id: u64, a: u64, b: u64) -> Pipe {
    Pipe {
        id: PipeId(id),
        a: BallId(a),
        b: BallId(b),
        pipe_base_thickness: 0.5,
        pipe_stability: 1.0,
        last_blocked_at: None,
        blocked_pass_count_stored: 0,
        last_flowed: chrono::Utc::now(),
        source: PipeSource::NewBall,
        status: PipeStatus::Active,
        revision: 0,
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("dayu_commit_bench_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = TriviumStorage::with_dim(dir.to_str().unwrap(), DIM)?;
    let now = chrono::Utc::now();

    // 预热
    {
        let mut tx = store.begin_transaction().await?;
        for i in 0..100u64 {
            tx.upsert_ball(&make_ball(i, now)).await?;
        }
        tx.commit().await?;
    }

    // ---- 测试 1：单事务写 N 球 + N-1 管道 ----
    let t0 = Instant::now();
    {
        let mut tx = store.begin_transaction().await?;
        for i in 100..(100 + N) {
            tx.upsert_ball(&make_ball(i, now)).await?;
        }
        for i in 0..(N - 1) {
            tx.upsert_pipe(&make_pipe(i, 100 + i, 101 + i)).await?;
        }
        tx.commit().await?;
    }
    let batch = t0.elapsed();
    println!(
        "[单事务] {} 球 + {} 管道 = {:.3}s（{:.0} 写入/秒）",
        N,
        N - 1,
        batch.as_secs_f64(),
        (2 * N - 1) as f64 / batch.as_secs_f64()
    );

    // ---- 测试 2：逐事务写 100 个 ----
    let t1 = Instant::now();
    for i in 0..100u64 {
        let mut tx = store.begin_transaction().await?;
        tx.upsert_ball(&make_ball(10_000 + i, now)).await?;
        tx.commit().await?;
    }
    let single = t1.elapsed();
    println!(
        "[逐事务] 100 球 = {:.3}s（{:.0} 写入/秒）",
        single.as_secs_f64(),
        100.0 / single.as_secs_f64()
    );

    println!(
        "\n单事务 vs 逐事务 吞吐比：{:.1}x",
        ((2 * N - 1) as f64 / batch.as_secs_f64()) / (100.0 / single.as_secs_f64())
    );

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
