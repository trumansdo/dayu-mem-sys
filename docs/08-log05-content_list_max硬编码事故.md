# 08-log05 · `content_list_max` 硬编码事故

> 归属：`docs/08-切分.md` §5
>
> 结论：内容列表上限从硬编码 100 改回配置项，默认 5。

## 目的

这不是一个实验，是一次**事故记录**。

`docs/01` 2.11 与 `docs/02` 2.11 都写「内容列表默认上限 5 条、可配（`content_list_max`）」。

但代码实际是：

```rust
// crates/dayu-core/src/lib.rs:139（修复前）
content_list_max: 100,
```

而 `Ball::default()`（`crates/dayu-domain/src/types/entities.rs:481`）是 `5`。

**新建球一律走 `build_ball`，所以线上实际值是 100，不是 5。且 `content_list_max` 不在任何配置结构里——`grep content_list_max crates/dayu-domain/src/types/config.rs` 无结果，改不了。**

## 影响

| 项 | 后果 |
|:--|:--|
| 存储 | 100 条 × 170 字符 ≈ 17 KB/球 payload，1 万球 = 170 MB（设计值是 5 条 ≈ 850 KB） |
| `demote_overflow` | 软上限 100 / 硬上限 200 才触发淘汰，等于**淘汰机制几乎不生效** |
| 语义 | 一个球能塞 100 条不同表述，与「一个球代表一件事」的设计意图相悖——该靠分裂机制（`docs/01` 3.17）拆开的球被硬塞进同一个 |
| 可观测性 | `docs/01` 9.8 的 `settle_*` 指标假设内容列表会溢出，实际不溢出，指标失去意义 |

**最严重的是第三项**：它不只是「存多了」，是让「球 = 一件事」这个核心抽象失效。

## 修复

### ① 进配置

```rust
pub struct CreateConfig {
    /// 新球的内容列表上限（`docs/01` 2.11）
    ///
    /// 写进球自己的 `Ball::content_list_max`，不是全局常量——已经落库的球
    /// 不会因为改配置而变，只有新球采用新值。
    ///
    /// **5 是设计值**：一个球代表「一件事」，超过 5 条不同表述基本说明
    /// 它已经不只是「一件事」了，该靠分裂机制（`docs/01` 3.17）拆开，
    /// 而不是靠加大上限把矛盾塞进同一个球。
    pub content_list_max: usize,
}
// Default: content_list_max: 5
```

### ② `build_ball` 从配置读

```rust
// crates/dayu-core/src/lib.rs:139
content_list_max: cfg.content_list_max,   // 原来硬编码 100
```

### ③ 配置校验

`crates/dayu-config/src/lib.rs` 里加了边界检查（上限必须 > 0 且 ≤ 硬上限的一半，否则 `demote_overflow` 的软/硬两档失去意义）。

## 为什么之前没被发现

**三个原因叠加**：

1. **文档写的是设计值（5），代码是另一个值（100）**——没人对照过
2. **`Ball::default()` 是 5**——单元测试构造的球用默认值，不暴露问题
3. **`build_ball` 是唯一的生产路径**——只有端到端测试才能发现，而端到端测试不检查 payload 大小

**这是「默认值 + 唯一生产路径」组合的经典陷阱**：默认值让人以为没问题，唯一路径让人无法通过配置发现。

## 被推翻的假设

| 假设 | 结果 |
|:--|:--|
| 「`content_list_max` 是可配的」 | ❌ 根本不在配置结构里 |
| 「默认值是 5」 | ❌ `Ball::default()` 是 5，但 `build_ball` 硬编码 100 |
| 「淘汰机制在生效」 | ❌ 软上限 100 / 硬上限 200，实际几乎不触发 |

## 遗留

- 已落库的球仍是 100 条上限（写进球自己的 `content_list_max`），只有新球采用 5
- 没有迁移脚本把已有球的上限改小（改小会导致超限内容被 `demote_overflow` 淘汰，需要人工确认）

## 教训

**「可配」必须验证**：文档说可配，就要 `grep` 配置结构确认字段存在。这次 `grep content_list_max crates/dayu-domain/src/types/config.rs` 一条结果都没有，是最直接的证据。

**默认值与生产路径必须一致**：`Ball::default()` 与 `build_ball` 用同一个常量，或者干脆不让 `Ball` 有 `Default`。
