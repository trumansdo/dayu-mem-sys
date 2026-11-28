//! 填充层与序列化：骨架 → `Corpus`，可选的自然度增强。
//!
//! # 为什么默认不调 LLM
//!
//! 实测本地 `E:/data/.lmstudio/` 下只有 embedding 与 reranker 模型，
//! 没有 chat 模型。强行引入会让流水线在无网络环境下不可用。
//!
//! 更重要的是：**LLM 改写会破坏「evidence 是 content 子串」这条硬约束。**
//! 所以 [`LlmFiller`] 只改写**不承载 evidence 的单元**，
//! 承载 evidence 的单元原样保留——这是安全边界，不是性能优化。

use crate::recipe::UnitRef;
use crate::scenario::UnitRole;
use crate::schema::{
    ChunkExpectation, Corpus, Expectation, Probe, Role, Turn,
};
use crate::skeleton::Skeleton;
use std::collections::HashSet;

/// 填充错误。
#[derive(Debug, thiserror::Error)]
pub enum FillError {
    #[error("HTTP 请求失败: {0}")]
    Http(String),
    #[error("响应格式异常: {0}")]
    BadResponse(String),
    #[error("配置缺失: {0}")]
    Config(String),
}

/// 填充策略。
pub trait Filler {
    /// 就地修改骨架。实现必须保证承载 evidence 的单元文本不变。
    fn fill(&self, skeleton: &mut Skeleton) -> Result<(), FillError>;
}

/// 默认策略：不做事。骨架的模板文本已经是可用语料。
pub struct NoopFiller;

impl Filler for NoopFiller {
    fn fill(&self, _skeleton: &mut Skeleton) -> Result<(), FillError> {
        Ok(())
    }
}

/// LLM 改写策略（实验性，默认不启用）。
///
/// 只改写 `roles_to_rewrite` 里指定角色的单元，且跳过所有承载 evidence 的单元。
pub struct LlmFiller {
    /// OpenAI 兼容端点，如 `http://127.0.0.1:1234/v1/chat/completions`
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
    /// 只改写这些角色
    pub roles_to_rewrite: Vec<UnitRole>,
    /// 单次请求超时（秒）
    pub timeout_secs: u64,
}

impl LlmFiller {
    /// 从环境变量构造：`CORPUS_LLM_ENDPOINT` / `CORPUS_LLM_MODEL` / `CORPUS_LLM_KEY`。
    pub fn from_env() -> Result<Self, FillError> {
        let endpoint = std::env::var("CORPUS_LLM_ENDPOINT")
            .map_err(|_| FillError::Config("未设置 CORPUS_LLM_ENDPOINT".into()))?;
        let model = std::env::var("CORPUS_LLM_MODEL")
            .map_err(|_| FillError::Config("未设置 CORPUS_LLM_MODEL".into()))?;
        let api_key = std::env::var("CORPUS_LLM_KEY").unwrap_or_default();
        Ok(Self {
            endpoint,
            model,
            api_key,
            roles_to_rewrite: vec![UnitRole::Background, UnitRole::Detail],
            timeout_secs: 60,
        })
    }
}

impl Filler for LlmFiller {
    fn fill(&self, skeleton: &mut Skeleton) -> Result<(), FillError> {
        // 承载 evidence 的单元不能改
        let mut protected: HashSet<UnitRef> = HashSet::new();
        for r in skeleton.recall.iter().chain(&skeleton.not_recall) {
            protected.insert(*r);
        }

        for (ti, turn) in skeleton.turns.iter_mut().enumerate() {
            for (ui, unit) in turn.units.iter_mut().enumerate() {
                if protected.contains(&UnitRef { turn: ti, unit: ui }) {
                    continue;
                }
                if !self.roles_to_rewrite.contains(&unit.role) {
                    continue;
                }
                let rewritten = self.rewrite(&unit.text)?;
                // 改写后重算 range：同 turn 内后续单元的 range 会失效，
                // 所以只在 turn 末尾统一重建（见下方）
                unit.text = rewritten;
            }
            // 重建所有 range
            let mut offset = 0usize;
            for unit in turn.units.iter_mut() {
                let start = offset;
                offset += unit.text.len();
                unit.range = start..offset;
            }
            turn.content = turn.units.iter().map(|u| u.text.as_str()).collect();
        }
        Ok(())
    }
}

impl LlmFiller {
    fn rewrite(&self, text: &str) -> Result<String, FillError> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": "你是一个改写助手。把给定文本改写得自然口语化，保持信息量不变，只输出改写后的文本。"},
                {"role": "user", "content": text},
            ],
            "temperature": 0.7,
            "max_tokens": 512,
        });
        let mut req = ureq::post(&self.endpoint)
            .header("Content-Type", "application/json");
        if !self.api_key.is_empty() {
            req = req.header("Authorization", &format!("Bearer {}", self.api_key));
        }
        let resp = req
            .send_json(&body)
            .map_err(|e| FillError::Http(e.to_string()))?;
        let v: serde_json::Value = resp
            .into_body()
            .read_json()
            .map_err(|e| FillError::BadResponse(e.to_string()))?;
        v["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.trim().to_string())
            .ok_or_else(|| FillError::BadResponse("缺 choices[0].message.content".into()))
    }
}

/// 裁剪 evidence：从单元文本里截出「包含核心实体词的那一句」。
///
/// # 为什么要裁
///
/// 单元模板常带干扰信息（`{service}最近{symptom}，只在{trigger}时出现。`）。
/// 整句作为 evidence 会让「证据」包含与 query 无关的部分，
/// 测出来的召回是「碰巧整句相似」而不是「命中了关键事实」。
///
/// 裁到句末的好处：evidence 仍然是 `content` 的逐字子串，
/// 但只保留 query 真正需要的那一段。
///
/// 找不到任何 key_word 时保留全文——`validate` 的 L3b 会报错，
/// 而不是在这里静默返回空串。
fn clip_evidence(text: &str, key_words: &[String]) -> String {
    let end_kw = key_words
        .iter()
        .filter(|kw| !kw.is_empty())
        .filter_map(|kw| text.find(kw.as_str()).map(|i| i + kw.len()))
        .min();

    let Some(end_kw) = end_kw else {
        return text.to_string();
    };

    // 向右找句末，最多再走 60 字节（约 20 个汉字）
    let tail = text[end_kw..]
        .char_indices()
        .take_while(|(i, _)| *i < 60)
        .find(|(_, c)| matches!(c, '。' | '！' | '？'))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);

    text[..end_kw + tail].to_string()
}

/// 把骨架序列化成 `Corpus`。
///
/// `evidence` 按 `key_words` 裁到关键句，再按单元范围截取，
/// 天然是 `content` 的子串。`reason` 用角色名生成，保证非空（L2 要求）。
pub fn emit(sk: &Skeleton) -> Corpus {
    let turns: Vec<Turn> = sk
        .turns
        .iter()
        .enumerate()
        .map(|(i, t)| Turn {
            turn_idx: i,
            role: Role::User,
            content: t.content.clone(),
        })
        .collect();

    let to_expectation = |r: UnitRef| Expectation {
        source_turn: r.turn,
        evidence: clip_evidence(sk.unit_text(r), &sk.key_words),
        reason: reason_of(sk, r),
    };

    let expected_recall: Vec<Expectation> = sk.recall.iter().copied().map(to_expectation).collect();
    let expected_not_recall: Vec<Expectation> =
        sk.not_recall.iter().copied().map(to_expectation).collect();

    let expected_chunks: Vec<ChunkExpectation> = sk
        .chunks
        .iter()
        .map(|c| ChunkExpectation {
            source_turn: c.turn,
            should_split_into: c.count,
            boundary_hint: c.hint.to_string(),
        })
        .collect();

    Corpus {
        corpus_id: sk.corpus_id.clone(),
        domain: sk.domain,
        test_group: sk.group,
        turns,
        probe: Probe {
            at_turn: sk.at_turn,
            query: sk.query.clone(),
            expected_recall,
            expected_not_recall,
        },
        expected_chunks,
        key_words: sk.key_words.clone(),
        scenario: sk.scenario.clone(),
    }
}

/// 由角色生成 `reason`。
fn reason_of(sk: &Skeleton, r: UnitRef) -> String {
    let role = sk
        .turns
        .get(r.turn)
        .and_then(|t| t.units.get(r.unit))
        .map(|u| u.role);
    let group = sk.group.as_str();
    match role {
        Some(UnitRole::Background) => format!("{group}: 背景信息，query 直接询问的对象"),
        Some(UnitRole::Constraint) => format!("{group}: 约束条件，与 query 相关"),
        Some(UnitRole::Detail) => format!("{group}: 具体细节，query 需要的那一句"),
        Some(UnitRole::Conclusion) => format!("{group}: 结论，query 要回答的内容"),
        Some(UnitRole::Correction) => format!("{group}: 纠正后的表述"),
        Some(UnitRole::Distractor) => format!("{group}: 干扰项，与 query 无关"),
        Some(UnitRole::Question) => format!("{group}: 用户提问"),
        None => format!("{group}: 引用越界"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipe::plan_for;
    use crate::scenario;
    use crate::schema::{Domain, TestGroup};
    use crate::skeleton::instantiate;
    use crate::validate::validate_one;

    fn build(domain: Domain, group: TestGroup) -> Corpus {
        let main = scenario::scenarios_of(domain).next().unwrap();
        let plan = plan_for(group);
        let foreign = if plan
            .turns
            .iter()
            .any(|t| matches!(t, crate::recipe::TurnSpec::Foreign(_)))
        {
            crate::skeleton::pick_foreign(main, group, 42)
        } else {
            None
        };
        let id = format!("{}-{}-001", domain.prefix(), group.as_str());
        let sk = instantiate(&id, main, foreign, &plan);
        emit(&sk)
    }

    /// 所有组 × 所有领域，emit 后必须通过 L1–L3。
    #[test]
    fn emit_passes_validation() {
        for d in Domain::ALL {
            for g in TestGroup::ALL {
                let c = build(d, g);
                let issues = validate_one(&c);
                assert!(
                    issues.is_empty(),
                    "{d}/{g} 校验失败:\n{}",
                    issues
                        .iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                );
            }
        }
    }

    /// evidence 必须逐字是 content 子串（不经 squeeze）。
    #[test]
    fn evidence_is_verbatim_substring() {
        for d in Domain::ALL {
            for g in TestGroup::ALL {
                let c = build(d, g);
                for e in c
                    .probe
                    .expected_recall
                    .iter()
                    .chain(&c.probe.expected_not_recall)
                {
                    let src = &c.turns[e.source_turn].content;
                    assert!(
                        src.contains(&e.evidence),
                        "{d}/{g}: evidence `{}` 不是 turns[{}] 的逐字子串",
                        e.evidence,
                        e.source_turn
                    );
                }
            }
        }
    }

    #[test]
    fn reason_is_never_empty() {
        for d in Domain::ALL {
            for g in TestGroup::ALL {
                let c = build(d, g);
                for e in c
                    .probe
                    .expected_recall
                    .iter()
                    .chain(&c.probe.expected_not_recall)
                {
                    assert!(!e.reason.trim().is_empty(), "{d}/{g} reason 为空");
                }
            }
        }
    }

    #[test]
    fn noop_filler_is_noop() {
        let main = scenario::scenarios_of(Domain::Engineering).next().unwrap();
        let plan = plan_for(TestGroup::T1);
        let mut sk = instantiate("eng-T1-001", main, None, &plan);
        let before: Vec<String> = sk.turns.iter().map(|t| t.content.clone()).collect();
        NoopFiller.fill(&mut sk).unwrap();
        let after: Vec<String> = sk.turns.iter().map(|t| t.content.clone()).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn emit_roundtrips_through_json() {
        let c = build(Domain::Medical, TestGroup::T3);
        let s = serde_json::to_string_pretty(&c).unwrap();
        let back: Corpus = serde_json::from_str(&s).unwrap();
        assert_eq!(back.corpus_id, c.corpus_id);
        assert_eq!(back.turns.len(), c.turns.len());
        assert_eq!(back.probe.query, c.probe.query);
    }
}
