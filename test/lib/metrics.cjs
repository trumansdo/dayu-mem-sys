// 注入准确率指标
//
// 定义（用户口径）：最终注入的球，在「与查询相似度 > 0.3 的球」里占多少。
// 低于 0.3 可以认为与查询没多大关系，不该算进「应该被注入」的集合。
//
// 为什么不用「注入集里有多少是相关的」（精确率）作为主指标：
// 注入预算是固定的，系统可以选择「少注入但准」或「多注入但杂」。
// 主指标看**召回**——该注入的相关记忆有没有被带回来，漏掉记忆比多带一条
// 噪音更难被用户察觉（用户不知道系统漏了什么）。

/** 余弦相似度；维度不一致返回 0（调用方应视为「不可比」） */
function cosine(a, b) {
  if (!a || !b || a.length !== b.length) return 0;
  let dot = 0;
  let na = 0;
  let nb = 0;
  for (let i = 0; i < a.length; i++) {
    dot += a[i] * b[i];
    na += a[i] * a[i];
    nb += b[i] * b[i];
  }
  const d = Math.sqrt(na) * Math.sqrt(nb);
  return d === 0 ? 0 : dot / d;
}

/**
 * 单个查询的评分
 *
 * @param {number[]} queryVec      查询向量
 * @param {number[][]} ballVecs    全部球的向量
 * @param {Set<number>} injected   实际注入的球下标集合
 * @param {number} threshold       相关性阈值（默认 0.3）
 * @returns {{relevant:number, injected:number, hit:number, recall:number, precision:number, skip:string|null}}
 */
function score(queryVec, ballVecs, injected, threshold = 0.3) {
  const relevant = new Set();
  for (let i = 0; i < ballVecs.length; i++) {
    if (cosine(queryVec, ballVecs[i]) > threshold) relevant.add(i);
  }

  // 没有相关球：这个查询测不出召回率（分母为 0），必须显式跳过而不是记 0
  if (relevant.size === 0) {
    return {
      relevant: 0,
      injected: injected.size,
      hit: 0,
      recall: NaN,
      precision: injected.size === 0 ? NaN : 0,
      skip: 'no_relevant',
    };
  }

  let hit = 0;
  for (const i of injected) if (relevant.has(i)) hit++;

  return {
    relevant: relevant.size,
    injected: injected.size,
    hit,
    recall: hit / relevant.size,
    // 注入集为空时精确率无意义（0/0），记 NaN 而不是 0
    precision: injected.size === 0 ? NaN : hit / injected.size,
    skip: null,
  };
}

/** 一组查询的汇总：均值 + 分母加权（大查询权重更高） */
function aggregate(results) {
  const valid = results.filter((r) => r.skip === null);
  const skipped = results.length - valid.length;

  if (valid.length === 0) {
    return { queries: 0, skipped, recall: NaN, precision: NaN, macroRecall: NaN };
  }

  const sumRecall = valid.reduce((s, r) => s + r.recall, 0);
  const sumHit = valid.reduce((s, r) => s + r.hit, 0);
  const sumRelevant = valid.reduce((s, r) => s + r.relevant, 0);

  const withPrecision = valid.filter((r) => !Number.isNaN(r.precision));
  const sumPrecision = withPrecision.reduce((s, r) => s + r.precision, 0);

  return {
    queries: valid.length,
    skipped,
    // 微平均：所有查询的相关球合并后算一次——大查询（相关球多）权重更高
    recall: sumRelevant === 0 ? NaN : sumHit / sumRelevant,
    // 宏平均：每个查询等权——小查询不被大查询淹没
    macroRecall: sumRecall / valid.length,
    precision: withPrecision.length === 0 ? NaN : sumPrecision / withPrecision.length,
  };
}

/** 百分比格式化；NaN 输出 `—` 而不是 `0.0%` */
function pct(x, digits = 1) {
  if (Number.isNaN(x)) return '—';
  return `${(x * 100).toFixed(digits)}%`;
}

module.exports = { cosine, score, aggregate, pct };
