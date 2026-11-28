//! 词面索引的持久化实现
//!
//! 所有数据都在 TriviumDB 的 payload 里，向量恒为零（词面不需要向量，
//! 但 TriviumDB 是向量库，必须给一个）。

use crate::tokenize;
use crate::LexicalError;
use dayu_domain::types::BallId;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;
use triviumdb::database::TxBuilder;
use triviumdb::{Database, NodeId};

/// 词面库的向量维度
///
/// 词面索引不需要向量，但 `Database::open` 要求维度。取 4 而不是 1，
/// 是因为维度一旦创建不可更改，留一点余量避免将来想塞个小向量时
/// 被迫重建库。4 × f32 = 16 字节/节点，相对 payload 可忽略。
pub const LEX_DIM: usize = 4;

/// BM25 参数
#[derive(Debug, Clone, Copy)]
pub struct Bm25Params {
    /// 词频饱和参数
    pub k1: f64,
    /// 长度归一化参数
    pub b: f64,
}

impl Default for Bm25Params {
    fn default() -> Self {
        Self { k1: 1.2, b: 0.75 }
    }
}

/// 归一化尺度：`score / scale` 作为 `exp` 的指数
///
/// 取 8.0 的依据：典型 BM25 命中分在 2–15 之间（一个强匹配词的
/// `idf × (k1+1)` 约 3–6）。除以 8 后 `1 - exp(-x)` 在 0.22–0.85，
/// 既不饱和也不埋没。
///
/// 公开是为了让下游能把归一化分还原成原始 BM25 分（`-8·ln(1-y)`）。
/// 对照测试也需要它——拿参照实现比分数时必须先反变换，否则会把
/// 「公式对不对」和「归一化曲线对不对」混在一起。
pub const NORMALIZE_SCALE: f64 = 8.0;

/// 把原始 BM25 分压到 `[0, 1)`
///
/// 非线性而非线性：BM25 分的上界随查询词数增长（`Σ idf·(k1+1)`），
/// 线性缩放无法同时兼容 1 词查询和 10 词查询。`1 - exp(-x)` 天然
/// 有上界且单调，短查询与长查询落在同一量级。
fn normalize_bm25(raw: f64) -> f64 {
    if raw <= 0.0 {
        return 0.0;
    }
    1.0 - (-raw / NORMALIZE_SCALE).exp()
}

/// `normalize_bm25` 的逆变换，供测试与诊断用
pub fn denormalize_bm25(normalized: f64) -> f64 {
    if normalized <= 0.0 || normalized >= 1.0 {
        return f64::INFINITY;
    }
    -NORMALIZE_SCALE * (1.0 - normalized).ln()
}

/// 词面索引库
pub struct LexicalStore {
    db: Database<f32>,
    params: Bm25Params,
}

/// 倒排表：`球 id → (词频, 位置号)`
///
/// 位置号在追加时单调递增，同一球重新索引时旧位置号天然小于新位置号，
/// 删除时按位置号范围过滤即可。
type Postings = HashMap<u64, (u32, u32)>;

impl std::fmt::Debug for LexicalStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LexicalStore")
            .field("params", &self.params)
            .finish_non_exhaustive()
    }
}

impl LexicalStore {
    /// 打开（或创建）词面库
    ///
    /// # 为什么要校验词典版本
    ///
    /// 倒排索引存的是 token。词典一变（术语表改了、jieba 升级了），同一条
    /// 文本切出的 token 就变了——旧索引里存的是旧切法的 token，新查询用新
    /// 切法，两边对不上。这种失效是**静默**的：检索不报错，只是永远搜不到。
    ///
    /// 所以版本写在库里的固定节点上，打开时比对。不一致直接报错，让调用方
    /// 显式重建，而不是带着一个悄悄失效的索引跑下去。
    pub fn open(path: &Path, params: Bm25Params) -> Result<Self, LexicalError> {
        let p = path
            .to_str()
            .ok_or_else(|| LexicalError::Db(format!("路径不是合法 UTF-8：{path:?}")))?;
        let db = Database::<f32>::open(p, LEX_DIM)
            .map_err(|e| LexicalError::Db(format!("[LEX_OPEN] {e}")))?;
        let store = Self { db, params };
        store.ensure_dict_version()?;
        Ok(store)
    }

    /// 比对词典版本：新库写入，旧库不一致就报错
    fn ensure_dict_version(&self) -> Result<(), LexicalError> {
        let current = crate::token::dict_version();
        match self.read_payload(dict_node_id())? {
            None => Ok(()),
            Some(v) => {
                let stored = v.get("v").and_then(|x| x.as_str()).unwrap_or_default();
                if stored == current {
                    Ok(())
                } else {
                    Err(LexicalError::DictMismatch {
                        stored: stored.to_string(),
                        current,
                    })
                }
            }
        }
    }

    /// 开一个临时库（评测与集成测试用）
    ///
    /// 返回 `TempDir` 让调用方持有：一 drop 就删目录，不留垃圾。
    /// 生产路径一律用 `open`，不要用这个。
    pub fn open_tempdir() -> Result<(Self, tempfile::TempDir), LexicalError> {
        let dir =
            tempfile::tempdir().map_err(|e| LexicalError::Db(format!("[LEX_TEMPDIR] {e}")))?;
        let store = Self::open(&dir.path().join("lex.tdb"), Bm25Params::default())?;
        Ok((store, dir))
    }

    /// 已索引的球数
    pub fn doc_count(&self) -> Result<usize, LexicalError> {
        let (n, _) = self.read_stats()?;
        Ok(n as usize)
    }

    /// 索引一个球（已存在则覆盖）
    pub fn upsert_ball(&mut self, ball_id: BallId, text: &str) -> Result<(), LexicalError> {
        self.upsert_batch(&[(ball_id, text.to_string())])
    }

    /// 批量索引
    ///
    /// # 为什么两阶段
    ///
    /// `TxBuilder` 只有写方法，读要用 `&self` 的 `get_payload`。两阶段
    /// 分开：先读全部旧状态，再一次性写。`&mut self` 保证中间没有其他
    /// 写入者，不存在丢失更新。
    pub fn upsert_batch(&mut self, items: &[(BallId, String)]) -> Result<(), LexicalError> {
        if items.is_empty() {
            return Ok(());
        }

        // ---- 阶段 1：读旧状态，累积每个词的增量 ----
        //
        // delta 的 value 是 `Option<(tf, dl)>`：`Some` = 该球在这个词上
        // 有 tf 次、球长 dl；`None` = 该球不再包含这个词。
        let mut delta: HashMap<String, HashMap<u64, Option<(u32, u32)>>> = HashMap::new();
        let mut ball_rows: Vec<(BallId, Vec<String>, u32)> = Vec::new();
        let mut doc_delta: i64 = 0;
        let mut len_delta: i64 = 0;

        for (ball_id, text) in items {
            let tokens = tokenize(text);
            let new_len = tokens.len() as u32;
            let new_tf = count_tf(&tokens);
            let old = self.read_ball_row(*ball_id)?;

            // 旧词里不在新词中的 → 从倒排表删掉该球
            if let Some((old_terms, _)) = &old {
                for t in old_terms {
                    if !new_tf.contains_key(t) {
                        delta.entry(t.clone()).or_default().insert(ball_id.0, None);
                    }
                }
            }
            // 新词 → 设置 tf 与球长
            for (t, tf) in &new_tf {
                delta
                    .entry(t.clone())
                    .or_default()
                    .insert(ball_id.0, Some((*tf, new_len)));
            }

            if old.is_none() {
                doc_delta += 1;
            }
            len_delta += i64::from(new_len) - i64::from(old.as_ref().map_or(0, |(_, l)| *l));

            ball_rows.push((*ball_id, new_tf.into_keys().collect(), new_len));
        }

        // ---- 阶段 2：写 ----
        let mut tx = TxBuilder::new();

        for (term, changes) in &delta {
            let id = term_node_id(term);
            let existing = self.read_postings(term)?;
            let mut postings = existing.clone().unwrap_or_default();
            for (ball, op) in changes {
                match op {
                    Some((tf, dl)) => {
                        postings.insert(*ball, (*tf, *dl));
                    }
                    None => {
                        postings.remove(ball);
                    }
                }
            }

            if postings.is_empty() {
                // 不能 `tx.delete`：`TriviumDB` 的删除是软删除（只把节点
                // 标成不存在），`get_payload` 不检查该标记，`read_postings`
                // 下次仍会读到旧 payload，旧词就永远删不掉。
                // 改成写空表：语义上是「这个词下没有任何球」。
                if existing.is_some() {
                    tx.update_payload(id, encode_postings(term, &postings));
                }
            } else {
                let payload = encode_postings(term, &postings);
                if existing.is_some() {
                    tx.update_payload(id, payload);
                } else {
                    tx.insert_with_id(id, &[0.0; LEX_DIM], payload);
                }
            }
        }

        for (ball_id, terms, len) in &ball_rows {
            let id = ball_node_id(*ball_id);
            let payload = json!({ "n": len, "t": terms });
            if self.read_ball_row(*ball_id)?.is_some() {
                tx.update_payload(id, payload);
            } else {
                tx.insert_with_id(id, &[0.0; LEX_DIM], payload);
            }
        }

        let (n, total) = self.read_stats()?;
        let new_n = (i64::try_from(n).unwrap_or(i64::MAX) + doc_delta).max(0);
        let new_total = (i64::try_from(total).unwrap_or(i64::MAX) + len_delta).max(0);
        let stats = json!({ "n": new_n, "l": new_total });
        // 判断节点在不在，不能看 `n == 0 && total == 0`——`clear()` 之后
        // 统计也是 0/0，那样会走 `insert_with_id` 撞「节点已存在」。
        if self.read_payload(stats_node_id())?.is_none() {
            tx.insert_with_id(stats_node_id(), &[0.0; LEX_DIM], stats);
        } else {
            tx.update_payload(stats_node_id(), stats);
        }

        // 版本节点在首次写入时落下。放在这里而不是 `open` 里，因为
        // `open` 只有 `&self`——`TxBuilder` 要 `&mut self.db`。
        if self.read_payload(dict_node_id())?.is_none() {
            tx.insert_with_id(
                dict_node_id(),
                &[0.0; LEX_DIM],
                json!({ "v": crate::token::dict_version() }),
            );
        }

        self.db
            .commit_tx(tx)
            .map(|_| ())
            .map_err(|e| LexicalError::Db(format!("[LEX_COMMIT] {e}")))
    }

    /// 移除一个球
    pub fn remove_ball(&mut self, ball_id: BallId) -> Result<(), LexicalError> {
        let Some((terms, len)) = self.read_ball_row(ball_id)? else {
            return Ok(());
        };

        let mut tx = TxBuilder::new();
        for term in &terms {
            let id = term_node_id(term);
            let Some(mut postings) = self.read_postings(term)? else {
                continue;
            };
            postings.remove(&ball_id.0);
            if postings.is_empty() {
                tx.delete(id);
            } else {
                tx.update_payload(id, encode_postings(term, &postings));
            }
        }
        tx.delete(ball_node_id(ball_id));

        let (n, total) = self.read_stats()?;
        let new_n = i64::try_from(n).unwrap_or(0).saturating_sub(1).max(0);
        let new_total = i64::try_from(total)
            .unwrap_or(0)
            .saturating_sub(i64::from(len))
            .max(0);
        tx.update_payload(stats_node_id(), json!({ "n": new_n, "l": new_total }));

        self.db
            .commit_tx(tx)
            .map(|_| ())
            .map_err(|e| LexicalError::Db(format!("[LEX_REMOVE] {e}")))
    }

    /// 检索，返回 `(球, 归一化分 ∈ [0,1))`，按分降序
    pub fn search(&self, query: &str, top_k: usize) -> Result<Vec<(BallId, f64)>, LexicalError> {
        if top_k == 0 {
            return Ok(Vec::new());
        }
        let terms = tokenize(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let (n, total_len) = self.read_stats()?;
        if n == 0 || total_len == 0 {
            return Ok(Vec::new());
        }
        let n_f = n as f64;
        let avgdl = total_len as f64 / n_f;
        if avgdl <= 0.0 {
            return Ok(Vec::new());
        }

        let k1 = self.params.k1;
        let b = self.params.b;
        let mut scores: HashMap<u64, f64> = HashMap::new();

        for t in terms {
            let Some(postings) = self.read_postings(&t)? else {
                continue;
            };
            let df = postings.len() as f64;
            // Lucene 变体：`+1` 保证 idf 恒正（经典公式在 df > N/2 时为负）
            let idf = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln();

            for (ball, (tf, dl)) in postings {
                let tf = f64::from(tf);
                let denom = tf + k1 * (1.0 - b + b * f64::from(dl) / avgdl);
                if denom > 0.0 {
                    *scores.entry(ball).or_insert(0.0) += idf * tf * (k1 + 1.0) / denom;
                }
            }
        }

        let mut out: Vec<(BallId, f64)> = scores
            .into_iter()
            .map(|(id, s)| (BallId(id), normalize_bm25(s)))
            .collect();
        // 平局按 `BallId` 升序——`scores` 是 `HashMap`，迭代顺序每次不同，
        // 不打破平局就会让相同输入产生不同输出（测试 flaky、上游 rerank 抖动）。
        out.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        out.truncate(top_k);
        Ok(out)
    }

    /// 清空（重建前用）
    ///
    /// 不能 `tx.delete`：TriviumDB 的删除是软删除，`get_payload` 不检查
    /// 该标记，读回来的还是旧内容。改成把 payload 置空——`read_postings`
    /// 对空 payload 返回空倒排表，`read_ball_row` 返回 `None`。
    ///
    /// 分块提交：10 万节点一次性塞进 `TxBuilder` 会让 memtable 瞬间膨胀。
    pub fn clear(&mut self) -> Result<(), LexicalError> {
        let ids = self
            .db
            .all_node_ids()
            .map_err(|e| LexicalError::Db(format!("[LEX_SCAN] {e}")))?;
        let empty = json!({});
        let zero_stats = json!({ "n": 0, "l": 0 });
        for chunk in ids.chunks(1000) {
            let mut tx = TxBuilder::new();
            for id in chunk {
                // 统计节点置 0 而不是空表，否则 `read_stats` 的缺省解析
                // 会把「不存在」和「已清空」混为一谈。
                if *id == stats_node_id() {
                    tx.update_payload(*id, zero_stats.clone());
                } else if *id == dict_node_id() {
                    // 词典版本不是数据，是库自身的元信息。清空数据不能把它
                    // 抹掉，否则清完之后这个库就报 `DictMismatch`。
                    tx.update_payload(*id, json!({ "v": crate::token::dict_version() }));
                } else {
                    tx.update_payload(*id, empty.clone());
                }
            }
            self.db
                .commit_tx(tx)
                .map_err(|e| LexicalError::Db(format!("[LEX_CLEAR] {e}")))?;
        }
        Ok(())
    }

    // ---- 内部读 ----

    fn read_payload(&self, id: NodeId) -> Result<Option<Value>, LexicalError> {
        self.db
            .get_payload(id)
            .map_err(|e| LexicalError::Db(format!("[LEX_GET] {e}")))
    }

    /// 读一个词的倒排表：`ball → (tf, dl)`
    fn read_postings(&self, term: &str) -> Result<Option<Postings>, LexicalError> {
        let Some(v) = self.read_payload(term_node_id(term))? else {
            return Ok(None);
        };
        // `clear()` 把 payload 置为 `{}`，这里当空倒排表而不是报错——
        // 否则清空后再搜会拿到 `Corrupt`。
        let Some(p) = v.get("p").and_then(Value::as_object) else {
            return Ok(Some(Postings::default()));
        };
        let mut out = HashMap::with_capacity(p.len());
        for (k, val) in p {
            let ball: u64 = k
                .parse()
                .map_err(|_| LexicalError::Corrupt(format!("词节点 {term} 的球 ID 非数字：{k}")))?;
            let arr = val.as_array().ok_or_else(|| {
                LexicalError::Corrupt(format!("词节点 {term} 的球 {ball} 不是数组"))
            })?;
            let tf = arr.first().and_then(Value::as_u64).unwrap_or(1) as u32;
            let dl = arr.get(1).and_then(Value::as_u64).unwrap_or(1) as u32;
            out.insert(ball, (tf, dl));
        }
        Ok(Some(out))
    }

    /// 读球的词表与长度；不存在返回 `None`
    fn read_ball_row(
        &self,
        ball_id: BallId,
    ) -> Result<Option<(Vec<String>, u32)>, LexicalError> {
        let Some(v) = self.read_payload(ball_node_id(ball_id))? else {
            return Ok(None);
        };
        let len = v.get("n").and_then(Value::as_u64).unwrap_or(0) as u32;
        let terms = v
            .get("t")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some((terms, len)))
    }

    /// 读全局统计 `(doc_count, total_len)`
    fn read_stats(&self) -> Result<(u64, u64), LexicalError> {
        let Some(v) = self.read_payload(stats_node_id())? else {
            return Ok((0, 0));
        };
        Ok((
            v.get("n").and_then(Value::as_u64).unwrap_or(0),
            v.get("l").and_then(Value::as_u64).unwrap_or(0),
        ))
    }
}

// ---- 编码 ----

fn count_tf(tokens: &[String]) -> HashMap<String, u32> {
    let mut tf: HashMap<String, u32> = HashMap::with_capacity(tokens.len());
    for t in tokens {
        *tf.entry(t.clone()).or_insert(0) += 1;
    }
    tf
}

fn encode_postings(term: &str, postings: &HashMap<u64, (u32, u32)>) -> Value {
    let mut p = Map::with_capacity(postings.len());
    for (ball, (tf, dl)) in postings {
        p.insert(ball.to_string(), json!([tf, dl]));
    }
    json!({ "t": term, "p": p })
}

// ---- NodeId 分配 ----

/// FNV-1a 64 位
///
/// 不用 `DefaultHasher`：它不保证跨版本稳定，换个 Rust 版本库就读不出来了。
fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // 0 在 TriviumDB 里可能表示「无节点」
    if h == 0 { 1 } else { h }
}

fn term_node_id(term: &str) -> NodeId {
    fnv1a64(&format!("lex:t:{term}"))
}

fn ball_node_id(ball_id: BallId) -> NodeId {
    fnv1a64(&format!("lex:b:{}", ball_id.0))
}

fn stats_node_id() -> NodeId {
    fnv1a64("lex:stats")
}

fn dict_node_id() -> NodeId {
    fnv1a64("lex:dict")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &tempfile::TempDir) -> LexicalStore {
        LexicalStore::open(&dir.path().join("lex.tdb"), Bm25Params::default()).expect("开库")
    }

    #[test]
    fn upsert_then_search_finds_ball() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_ball(BallId(1), "连接池耗尽导致请求排队").expect("写入");

        let hits = s.search("连接池", 5).expect("检索");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, BallId(1));
        assert!(hits[0].1 > 0.0);
        assert_eq!(s.doc_count().expect("计数"), 1);
    }

    #[test]
    fn search_on_empty_store_returns_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = store(&dir);
        assert!(s.search("任何东西", 5).expect("检索").is_empty());
        assert_eq!(s.doc_count().expect("计数"), 0);
    }

    #[test]
    fn upsert_is_idempotent_on_doc_count() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_ball(BallId(1), "连接池耗尽").expect("第一次");
        s.upsert_ball(BallId(1), "连接池耗尽").expect("第二次");
        assert_eq!(s.doc_count().expect("计数"), 1);
    }

    #[test]
    fn upsert_replaces_old_terms() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_ball(BallId(1), "连接池耗尽").expect("旧文本");
        s.upsert_ball(BallId(1), "停车场车位满了").expect("新文本");

        // 旧词必须消失，否则 df 会虚高、idf 会虚低
        assert!(s.search("连接池", 5).expect("检索旧词").is_empty());
        let hits = s.search("停车场", 5).expect("检索新词");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, BallId(1));
    }

    #[test]
    fn remove_ball_clears_postings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_ball(BallId(1), "连接池耗尽").expect("写入");
        s.remove_ball(BallId(1)).expect("移除");

        assert!(s.search("连接池", 5).expect("检索").is_empty());
        assert_eq!(s.doc_count().expect("计数"), 0);
    }

    #[test]
    fn remove_absent_ball_is_noop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.remove_ball(BallId(99)).expect("移除不存在的球");
        assert_eq!(s.doc_count().expect("计数"), 0);
    }

    #[test]
    fn batch_upsert_indexes_all() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_batch(&[
            (BallId(1), "连接池耗尽".to_string()),
            (BallId(2), "连接池溢出".to_string()),
            (BallId(3), "停车场车位".to_string()),
        ])
        .expect("批量写入");

        assert_eq!(s.doc_count().expect("计数"), 3);
        let hits = s.search("连接池", 5).expect("检索");
        assert_eq!(hits.len(), 2, "两个球都含「连接池」");
    }

    #[test]
    fn batch_updates_shared_term_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        // 同一批里两个球共享「连接」，不能互相覆盖
        s.upsert_batch(&[
            (BallId(1), "连接池".to_string()),
            (BallId(2), "连接超时".to_string()),
        ])
        .expect("批量写入");

        let hits = s.search("连接", 5).expect("检索");
        assert_eq!(hits.len(), 2, "共享词的 postings 应同时含两个球");
    }

    #[test]
    fn clear_empties_everything() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_batch(&[(BallId(1), "连接池".to_string()), (BallId(2), "停车场".to_string())])
            .expect("写入");
        s.clear().expect("清空");

        assert_eq!(s.doc_count().expect("计数"), 0);
        assert!(s.search("连接池", 5).expect("检索").is_empty());
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("lex.tdb");
        {
            let mut s = LexicalStore::open(&path, Bm25Params::default()).expect("开库");
            s.upsert_ball(BallId(7), "索引持久化").expect("写入");
        }
        // 重新打开：不重建，直接从库里读
        let s = LexicalStore::open(&path, Bm25Params::default()).expect("重开");
        assert_eq!(s.doc_count().expect("计数"), 1);
        let hits = s.search("持久化", 5).expect("检索");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, BallId(7));
    }

    #[test]
    fn doc_length_affects_score() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_batch(&[
            (BallId(1), "连接池".to_string()),
            (BallId(2), "连接池 和 一大堆 其他 完全 无关 的 词 让 文档 变长".to_string()),
        ])
        .expect("写入");

        let hits = s.search("连接池", 5).expect("检索");
        assert_eq!(hits.len(), 2);
        // 短文档应该排在前面（长度归一化生效）
        assert_eq!(hits[0].0, BallId(1), "短文档应得分更高，实际 {hits:?}");
    }

    #[test]
    fn top_k_truncates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        for i in 1..=10 {
            s.upsert_ball(BallId(i), "连接池耗尽").expect("写入");
        }
        assert_eq!(s.search("连接池", 3).expect("检索").len(), 3);
    }

    #[test]
    fn empty_query_returns_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_ball(BallId(1), "连接池").expect("写入");
        assert!(s.search("", 5).expect("检索").is_empty());
        assert!(s.search("   ", 5).expect("检索").is_empty());
    }

    #[test]
    fn node_ids_are_distinct_and_stable() {
        assert_ne!(term_node_id("连接"), term_node_id("连接池"));
        assert_ne!(term_node_id("连接"), ball_node_id(BallId(1)));
        assert_ne!(stats_node_id(), term_node_id("stats"));
        assert_ne!(stats_node_id(), ball_node_id(BallId(0)));
        // 稳定性：同一输入永远同一 ID（换版本也不能变）
        assert_eq!(term_node_id("连接"), term_node_id("连接"));
        assert_eq!(fnv1a64(""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn punctuation_only_text_indexes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = store(&dir);
        s.upsert_ball(BallId(1), "，。！？").expect("写入");
        assert_eq!(s.doc_count().expect("计数"), 1, "球仍算一个文档");
        assert!(s.search("，。", 5).expect("检索").is_empty());
    }

    #[test]
    fn dict_version_is_recorded_and_mismatch_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("lex.tdb");
        {
            let mut s = LexicalStore::open(&path, Bm25Params::default()).expect("开库");
            s.upsert_ball(BallId(1), "连接池耗尽").expect("写入");
        }

        // 把版本改成「旧词典」，模拟词典升级后的旧库
        {
            let mut db = Database::<f32>::open(path.to_str().expect("UTF-8"), LEX_DIM).expect("直开");
            let mut tx = TxBuilder::new();
            tx.update_payload(dict_node_id(), json!({ "v": "old-dict" }));
            db.commit_tx(tx).expect("改版本");
        }

        let err = LexicalStore::open(&path, Bm25Params::default()).expect_err("应报版本不一致");
        match err {
            LexicalError::DictMismatch { stored, current } => {
                assert_eq!(stored, "old-dict");
                assert_eq!(current, crate::token::dict_version());
            }
            other => panic!("期望 DictMismatch，实际 {other:?}"),
        }
    }

    #[test]
    fn clear_keeps_dict_version() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("lex.tdb");
        {
            let mut s = LexicalStore::open(&path, Bm25Params::default()).expect("开库");
            s.upsert_ball(BallId(1), "连接池耗尽").expect("写入");
            s.clear().expect("清空");
        }
        // 清空后重开不能报版本不一致
        LexicalStore::open(&path, Bm25Params::default()).expect("清空后应能正常打开");
    }
}
