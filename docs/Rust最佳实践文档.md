# Rust 最佳实践文档

**基线**：Rust 1.99 stable（1.99.0 发布于 2026-10-01，当前 1.99.1）· Edition 2024（需 Rust ≥ 1.85）· 2026-11

---

## 卷首 · 总纲与红线

### 五条元原则

1. **先测量，再优化；先清晰，再微调**。没有基准数据的性能改动只是把成本换了个地方。
2. **让编译器承担检查**。需要大量运行时断言维持的设计，优先考虑类型级表达。
3. **`unsafe` 是契约，不是工具**。每个 `unsafe` 块都是一份需要证明的义务。
4. **行为不变优先于风格**。重构不改对外行为，风格服从可读性，可读性服从正确性。
5. **不抢跑**。只在 stable 上使用已稳定特性；nightly 特性（gen 块、Stream、async drop、specialization）不进生产基线。

### 层级用途（不是互斥规则集，是各层决策的检查清单）

| 层级 | 使用时机 |
| :--- | :--- |
| 语句级 / 块级 | 日常 code review 检查项 |
| 方法级 | 签名设计、错误设计评审 |
| 设计模式级 | 类型 / 模块边界决策 |
| 项目级 | crate 结构、测试策略 |
| 工程级 | CI、Cargo、发布流程 |

### 硬性红线（任何执行者——人或 AI Agent——不得违反）

- 禁止一次性重写整个项目；所有改动可增量编译、可独立测试、可独立回滚。
- 禁止在没有测试覆盖时大规模修改核心逻辑；先补测试，再重构。
- 禁止为追求风格改变对外行为；每步前后现有功能必须通过。
- 每个 `unsafe` 块必须附 `// SAFETY:` 注释；无注释的 unsafe 视为评审阻塞项。
- 方案与现有代码冲突时，以现有正确实现为准并记录偏差。

---

## 第一部分 · 分层清单 300 条

### 语句级（50 条）

**1.** 只在所有权确实需要转移时使用 `.into_iter()`；只读遍历优先 `&collection` 或 `.iter()`。
**2.** `if let` 用于"只关心一个匹配分支且失败后可继续"；失败即必须退出当前作用域时用 `let-else`。
**3.** 失败分支包含实质恢复逻辑时用 `match`，不要强行塞进 `if let` 或 `let-else`。
**4.** Edition 2024 的 let chains（1.88 稳定，仅限 2024 edition）可链式组合 `if let` 和布尔条件，替代嵌套 `if let`；链条过长时仍应拆成具名步骤。
**5.** `?` 只用于原样向上传播；需要改写错误类型时用 `map_err`，需要记录错误但继续传播时用 `inspect_err`。
**6.** 不要用 `let _ = ...` 静默 `#[must_use]` 返回值；确实要丢弃时加注释说明原因，而不是把警告关掉。
**7.** `let _` 立即析构，`let _name` 活到作用域结束；需要 RAII 守卫存活时不要写成 `let _ =`。
**8.** 对 `Option` / `Result` 的短小无副作用转换用 `map` / `and_then` / `filter`；涉及日志、指标、重试或多步恢复时切回显式 `match`。
**9.** `ok_or` 用于低成本错误值，`ok_or_else` 用于需要构造开销或副作用的错误；不要用 `expect` 掩盖可恢复错误。
**10.** `unwrap_or` / `unwrap_or_default` / `unwrap_or_else` 是合法回退，不是"反模式"；真正要避免的是无说明的 `unwrap()`。
**11.** 借用足以表达的只读参数用 `&str` / `&[T]` / `&T`，而不是 `&String` / `&Vec<T>` / `&Box<T>`。
**12.** 需要"有时借用、有时拥有"的返回值时用 `Cow<'_, T>`，不要无条件克隆。
**13.** 区分 `as_*`（廉价借用视图）、`to_*`（产生新拥有值）、`into_*`（消费 `self`）、`try_*`（可能失败）的命名契约。
**14.** 整数位操作使用标准库方法（`leading_zeros`、`count_ones`、`trailing_ones` 等），不要手写移位掩码。
**15.** 整数转换优先 `try_from` / `try_into`，`as` 只用于截断或符号语义明确且可接受的场合。
**16.** 字符串前后缀必须同时剥离时，先 `strip_prefix` 得到子切片再 `strip_suffix`，并检查两侧；不要分开独立判断后拼接。
**17.** 格式化数字只在测量过的分配敏感热路径中使用 `NumBuffer`（1.98 稳定的 `format_into`）；普通代码优先可读性。
**18.** 布尔谓词用 `is_` / `has_` / `can_` 前缀，让调用处读起来是断言句。
**19.** getter 直接以字段名命名（`fn field(&self) -> &Field`），不要加 `get_` 前缀。
**20.** 用 newtype 区分同一底层类型的领域含义；构造函数负责不变量，内部字段保持私有。
**21.** 布尔参数超过一个时用枚举代替，避免 `fn connect(true, false)` 这类调用处不可读的签名。
**22.** 公开枚举和含公开字段的 struct 考虑 `#[non_exhaustive]`，为未来扩展保留兼容空间。
**23.** `Option` 是零或一项的迭代器：`vec.extend(opt)`、`iter.chain(opt.iter())` 比手写 `if let` 更紧凑时就用。
**24.** 需要在 `&mut` 中取出字段时用 `mem::take` / `mem::replace`，不要先克隆再赋值。
**25.** `format!` 用于可读性优先的拼接；热路径需要预分配时用 `String::with_capacity` + `push_str`。
**26.** Edition 2021+ 闭包已按路径精确捕获，"部分借用、部分移动"通常无需手动干预；仅在需要强制整体捕获（如闭包内 `let _ = &x;`）或迁移旧 edition 代码时，才使用"内部块重绑定再 `move`"的旧技巧。
**27.** 浮点 `algebraic_*`（1.98 稳定）只在 API 契约明确允许重结合、未指定精度或 NaN/Inf 非确定性时使用；否则用普通运算保持可复现。
**28.** `unsafe` 块紧邻 `// SAFETY:` 注释，说明实际参数和生命周期为何满足该操作的前置条件。
**29.** Edition 2024 下 `unsafe_op_in_unsafe_fn` 默认警告（CI 建议提升为 deny）：`unsafe fn` 内部的 unsafe 操作仍应包在显式 `unsafe {}` 中。
**30.** `static mut` 视为软废弃（2024 中对其引用默认 deny）：用 `Mutex`、`Atomic*` 或 `LazyLock` 替代。
**31.** Edition 2024 中 `gen` 是保留关键字；从旧代码迁移时先重命名同名变量（或 `r#gen`）。
**32.** 尾表达式中的临时值在 Edition 2024 下先于局部变量析构；迁移后出现借用冲突时首先检查是否依赖了旧的临时值延长。
**33.** `if let` / `while let` / `match` 的 scrutinee 临时作用域已收窄；不要依赖旧版"临时值活到整个 `if let` 块结束"的行为。
**34.** 从旧 edition 迁移时先 `cargo fix --edition`，人工审查 diff 后再改 `edition = "2024"`；不要一步切换。
**35.** RPIT 在 Edition 2024 默认捕获所有作用域内生命周期；需要限制时显式写 `+ use<'a>`（precise capturing，1.82 稳定）。
**36.** 能写成 `const fn` 的纯计算函数尽量写 `const fn`，把工作前移到编译期。
**37.** `From` / `TryFrom` / `AsRef` / `IntoIterator` 语义合适时优先实现标准 trait，而不是发明 `to_foo` / `as_foo` 自定义转换。
**38.** RPIT 默认全捕获后，只在确需切断借用（如返回不依赖输入的迭代器）时用 `+ use<>` 收窄；不要机械地为每个 `impl Trait` 加 `use<>`——过度收窄同样是 API 噪音。
**39.** `if let` 链条中每个条件应短小且无副作用；把复杂布尔表达式提取为具名谓词。
**40.** 模式匹配中优先用 `..` 忽略剩余字段，而不是逐个列出所有字段，减少字段增删带来的改动。
**41.** 枚举匹配分支超过三个且每个分支有实质逻辑时，考虑把分支体提取为函数，保持 `match` 可扫描。
**42.** 切片索引前优先用 `get` / `get_mut` 并处理 `Option`，而不是直接 `[i]` 触发 panic；只有索引已由前置条件保证时才用直接索引。
**43.** 对"存在性检查后立即取值"的场景用 `if let Some(x) = map.get(&k)`，不要 `contains_key` 再 `get`；插入场景用 `entry` API 一次完成。
**44.** 迭代器链以消费者终止（`sum`、`count`、`find`、`for_each`、`try_for_each`），避免不必要的中间 `collect`。
**45.** 需要短路失败语义的迭代用 `try_for_each` / `try_fold`，不要手写 `for` 循环加 `?` 后再 `collect`。
**46.** `zip` 用于"并行推进两个等长或较短序列"，自然消除手动索引和边界检查推理。
**47.** 确定整除语义的分块用 `chunks_exact`；可能有不完整尾块时才用 `chunks`。
**48.** 切片的 `windows` 用于重叠窗口，`chunks` 用于不重叠块；选择前先明确"是否需要重叠"。
**49.** `VecDeque::retain_back(n)`（1.99 稳定）是"保留最后 n 个"，不是谓词过滤；不要把它当作 `retain` 的替代品。
**50.** 从 `Vec` 分解或重建时优先 `Vec::into_parts` / `from_parts`；从 `Box` 取非空指针时优先 `Box::into_non_null` / `from_non_null`（均 1.99 稳定），而不是旧式 `ManuallyDrop` + `from_raw_parts`。

### 块级（50 条）

**1.** 清晰迭代器链是默认写法；只有 profiler 证明成本在 `collect`、`clone`、分配或格式化上时才改写为循环。
**2.** 把 `collect`、`clone`、分配、格式化视为比迭代器适配器语法本身更可疑的性能信号。
**3.** 热路径中避免"先 `collect` 再 `iter()`"的往返；需要多遍处理时才保留具名中间集合。
**4.** 需要同时遍历两个等长切片时用 `zip`，让编译器证明配对遍历不会越界。
**5.** 确定整除时用 `chunks_exact`；它向读者和优化器都传达"每块长度严格相等"的信息。
**6.** 需要按结构遍历时优先 `windows` / `chunks` / `chunks_exact` / `split` 变体，而不是手写下标算术。
**7.** 对同一数据的只读子切片定位，用 `str::substr_range` / `[T]::subslice_range`（1.98 稳定）回到源偏移，不要按值搜索。
**8.** 局部作用域中需要"部分初始化"时，把 `Option` 替换为明确的中间类型或 builder 状态，不要在 `Option` 上反复 `unwrap`。
**9.** 一个函数内同一数据需要可变和只读视图交替时，用显式块限制可变借用的存活范围，而不是引入 `RefCell` 绕过检查。
**10.** 循环中需要修改集合而同时遍历时，先收集待修改键或索引，再单独修改；不要在遍历中原地增删。
**11.** 条件复杂且涉及多个 `let` 解构时，let chains 可以把"所有条件同时成立"表达为单一分支，减少嵌套。
**12.** Edition 2024 下块尾临时值先于局部变量析构；依赖旧顺序的代码迁移时优先重构数据流，而不是加 `clone` 或延长作用域。
**13.** `unsafe` 块尽量小，只包住"契约需要被证明的那次操作"，不要用大块 `unsafe` 掩盖边界。
**14.** 块级 `unsafe` 的健全性依赖同一模块内其他代码时，把模块保持私有（`pub(crate)` 或更小），使审计面与模块边界对齐。
**15.** 需要 FFI 回调或 C 变参时，1.99 起可直接定义 `extern "C" fn f(args: ...)`；`...` 的类型是 `VaList`（1.99 稳定），可读取类型受 `VaArgSafe` 约束，`next_arg::<T>()` 必须在 `unsafe` 中调用。
**16.** 裸指针布局查询用 `mem::size_of_val_raw` / `mem::align_of_val_raw` / `Layout::for_value_raw`（1.99 稳定，明确了 `Sized` 与 `!Sized` 的安全要求）；对 `!Sized` 裸指针，元数据必须来自同类型有效对象，不要沿用旧的不健全模式。
**17.** `Box::leak` 后不要再"回收"同一分配；1.99 官方文档明确反对此类 round-trip（与编译器优化及未来分配器 API 冲突），应改用 `into_non_null` / `into_raw`；此建议同样适用于其他 `leak` 函数。
**18.** 需要拥有型无效 UTF-8 替换时，优先 `String::from_utf8_lossy_owned`（1.99 稳定，但不保证复用原 `Vec` 分配）；`from_utf8` 失败后可用 `FromUtf8Error::into_utf8_lossy`（1.99）恢复，不要自己 `unsafe` 拼接。
**19.** `Vec::from_parts` 调用点必须显式验证指针/长度/容量与分配器的一致性；非空指针不证明布局或初始化。
**20.** 分块处理可能有不完整尾块时，在 `chunks` 循环外单独处理尾部，不要让尾块逻辑混入主循环。
**21.** 迭代器链中 `filter` 后紧接 `map` 时优先合并为单次 `filter_map`，减少适配器层数和中间状态。
**22.** 需要"找到第一个满足条件的元素并转换"时用 `find_map`，而不是 `filter().next().map()`。
**23.** `scan` 适合有状态累积但不需要完整 `fold` 结果的中间流；如果最终只需要一个值，直接用 `fold` / `try_fold`。
**24.** 对 `Result` 集合做"全部成功才收集"用 `collect::<Result<Vec<_>, _>>()`；需要部分成功报告时改用显式循环并累积错误。
**25.** 块内需要"提前退出并携带值"时，用带标签的 `break 'label value`，而不是引入 `Option` 标记变量。
**26.** `if` 表达式两个分支类型不同但需要统一时，用 `&dyn Trait` 做块内栈上动态分发，避免 `Box` 分配。
**27.** 一个块中需要多个 RAII 守卫按特定顺序析构时，用具名 `_guard` 绑定控制顺序；`_` 立即析构会破坏顺序。
**28.** `Drop` 清理不应用于"必须执行"的语义；abort、无限循环或 panic-in-unwind 都可能跳过析构器。
**29.** 需要"交换后使用"的 `&mut` 字段用 `mem::take` / `Option::take`；`take` 依赖 `Default` 时确认空值不分配或分配可接受。
**30.** 闭包需要捕获 `&self` 的一部分和 `move` 另一部分时，先确认 2021+ 精确捕获是否已满足需求（通常满足），再考虑显式拆分变量。
**31.** 异步块中跨 `.await` 持有的借用要尽量短；长生命周期守卫在 `.await` 前显式 `drop` 或缩小作用域。
**32.** `select!` / `join!` 等并发块中，每个分支的取消安全性要单独审查，不要假设所有 future 在任意点取消都无副作用。
**33.** 块级错误上下文用 `.with_context(|| ...)` 惰性构造；不要无条件 `format!` 拼接错误字符串再丢弃。
**34.** `inspect_err` 适合块内记录错误但不改变错误类型；`map_err` 适合块边界翻译错误类型；两者不要混用为"记录并改写"的隐式约定。
**35.** 对切片做"先验证再直接索引"的块，把验证写成 `debug_assert!` 加前置条件注释，让优化构建中直接索引的假设可审计。
**36.** 需要 SIMD 友好分块时，固定块大小（如 `chunks_exact(4)` 或 `array_chunks`）比动态块大小更容易让 LLVM 向量化。
**37.** 块内需要临时替换整个枚举变体时，用 `mem::replace` 返回旧值，而不是先 `clone` 再赋值。
**38.** 迭代器链中 `enumerate` 只在你确实需要索引时使用；不需要索引时不要为了"可能有用"引入。
**39.** `flat_map` 用于"每项产生零或多个"，`filter_map` 用于"每项产生零或一个"；语义不同，不要混用。
**40.** 需要"取前 n 个且 n 可能大于长度"时 `take(n)` 已安全截断，不需要额外 `min(len)`。
**41.** `peekable` 适合需要一次前瞻的解析循环；如果前瞻深度超过一，改用索引或显式游标。
**42.** 块内匹配 `Option<&T>` 时优先用 `as_deref` / `as_ref` 统一视图，而不是为 `Some` / `None` 分别写不同借用模式。
**43.** `Cow` 在块内被多次使用时，尽早 `into_owned` 或保持 `Borrowed` 的决策应基于调用次数，而不是"避免一次 clone"的直觉。
**44.** 需要"在 `&mut self` 方法中暂时移出字段做处理再放回"时，用 `Option` 占位或 `mem::replace`，而不是 `unsafe` 裸指针。
**45.** 尾表达式返回引用时，确认被引用值不是本块内的临时值；Edition 2024 的收窄规则会让旧代码的隐式延长失效。
**46.** 块内 `match` 的每个分支返回类型必须统一；需要"某些分支不返回值"时用 `()` 显式统一，而不是依赖 `;` 的微妙规则。
**47.** `while let` 的 scrutinee 在 Edition 2024 下临时作用域收窄；循环体中依赖旧临时值寿命的代码应显式绑定到局部变量。
**48.** 对 `Vec` 做"先 `drain` 再重新填充"的就地转换用 `drain` 配合原容量，避免新分配。
**49.** 块级 `macro_rules!` 卫生性有限时，优先用函数或泛型；宏只用于语法糖，不用于隐藏控制流。
**50.** 需要"在块内产生多个值但只在全部成功时保留"时用 `try_fold` 累积到临时结构，最后一次性返回，而不是先部分写入再回滚。

### 方法级（50 条）

**1.** 参数验证优先在类型层面完成；不能类型化时在方法入口显式返回 `Result`，不要深处 `panic`。
**2.** 库方法返回错误时用 `thiserror` 定义域特定错误枚举；应用层边界用 `anyhow` 聚合上下文。
**3.** 不要在库的公共 API 中暴露 `anyhow::Error`；调用者需要 `match` 结构化错误类型。
**4.** 边界 crate 可以在对外边缘用 `thiserror`，内部用 `anyhow`；纯内部工具 crate 可以全程 `anyhow`。
**5.** 返回 `impl Trait` 用于单次输入多态或隐藏具体迭代器类型；多个参数需共享同一类型时用泛型。
**6.** 只读迭代器方法返回 `impl Iterator<Item = &T> + '_`，把借用关系显式暴露给调用者。
**7.** 默认静态分发（泛型 / `impl Trait`）；只有需要异构集合、类型擦除或测量表明动态分发收益更大时才用 `dyn Trait`。
**8.** 需要 `dyn Trait` 但某个方法破坏对象安全时，用 `where Self: Sized` 把该方法排除在 vtable 之外，保留 trait 的 dyn 兼容性。
**9.** 封闭集合用枚举，开放扩展点用 trait；不要用"全能 trait"同时承担两者。
**10.** trait 保持小而专注；大 trait 强迫实现者提供无关方法，也让调用者难以判断真实依赖。
**11.** 为公共类型主动实现 `From` / `TryFrom` / `AsRef` / `IntoIterator` / `Display` / `Error`；语义合适时 `derive` 标准 trait。
**12.** `new()` 无参且可失败时用 `Default` 或 `try_new`；有明确常用参数时用 `new(...)`；次级构造用 `from_...`。
**13.** 流式 setter 用 `with_...`（消费 `self` 返回 `Self`）；原地 setter 用 `set_...(&mut self)`；两者不要混用。
**14.** 构造复杂、需要验证或可失败时用独立 `Builder` + `build() -> Result`；简单不可失败配置用内联 `with_...` 即可。
**15.** `append_...` / `extend_...` 用于批量追加；单个追加用 `push_...` / `with_...`，命名应反映批量语义。
**16.** 方法返回借用数据时，生命周期标注只约束实际需要的输入，不要写比必要更宽松的 `'a` 导致调用处借用过长。
**17.** 接受 `impl Into<T>` 在"调用者可能传 `T` 或可转换类型"时简化 API；如果只需要一种类型，不要为"看起来灵活"加 `Into`。
**18.** `&self` 只读方法不修改逻辑状态；需要内部可变性时用 `Cell` / `RefCell` / `Mutex` 并显式标注，不要用 `&mut self` 隐式要求独占。
**19.** 返回 `Result` 的方法不应同时返回"部分成功"的副作用；需要部分成功时返回专门的结构体，让调用者显式处理。
**20.** `panic!` 只用于违反内部不变量、调用者无法恢复的契约破坏；可恢复错误一律 `Result`。
**21.** 文档注释中的 `# Panics` 只列真正可能 panic 的输入；如果方法文档写了 `# Panics`，实现中应有对应的 `assert!` / `panic!`。
**22.** `#[must_use]` 用于"忽略返回值几乎总是 bug"的方法（如返回新的拥有值、错误、布尔判断）；不要滥用到纯 setter。
**23.** 方法的 `#[inline]` 只用于跨 crate 的小型热函数；大函数和泛型默认已单态化，加 `#[inline]` 可能增加代码体积而无收益。
**24.** `#[cold]` 用于几乎不会走到的错误构造路径，帮助编译器把热路径布局得更紧凑。
**25.** trait 默认方法应保持"可实现也可不实现"的语义；如果默认实现依赖其他方法且可能低效，在文档中说明覆盖时机。
**26.** 扩展 trait 用于给外部类型添加便利方法；扩展 trait 应保持小，且方法名避免与未来标准库方法冲突。
**27.** 方法签名中 `Option<&T>` 与 `&Option<T>` 语义不同：前者表示"可能没有引用"，后者表示"引用的 `Option` 一定存在"；按真实语义选择。
**28.** 返回 `Option<&T>` 的 getter 比返回 `&T` 加单独 `contains` 更符合 Rust 惯例，调用者用 `?` / `if let` 自然处理。
**29.** 对"可能不需要分配"的字符串处理，参数用 `&str`，返回用 `Cow<'_, str>`；只有确实创建新数据时才返回 `String`。
**30.** `to_owned` / `clone` 在方法内部被用来"满足借用检查器"时，先尝试重构数据流；方法级克隆往往是上游所有权设计问题的信号。
**31.** 异步方法返回 `impl Future` 时，确保 future 不捕获不必要的 `&self` 长期借用；必要时把所需数据提前复制或拆分。
**32.** trait 中的 `async fn`（AFIT，自 1.75 稳定）优先直接使用；需要 `dyn` 异步分派或需约束返回 future 为 `Send` 时，才保留 `async-trait` 或手写 `-> impl Future + Send` 签名。
**33.** 泛型方法的 trait bound 放在 `where` 子句中，保持签名主体可读；多个 bound 按"核心 trait 在前"排列。
**34.** 返回 `impl Trait` 的方法，其具体类型变化（含 auto trait 泄漏）在库中可能是破坏性变更；公共 API 需要稳定返回类型时用具名类型或泛型，并用 `cargo-semver-checks` 把关。
**35.** 方法的错误类型应该携带足够的结构化字段供调用者 `match`；只含 `String` 的错误枚举会迫使下游解析字符串。
**36.** `From<ErrorA> for ErrorB` 用于错误边界翻译，在方法中优先 `?` 自动转换；需要额外上下文时用 `map_err` 包一层，而不是在 `From` 中丢失信息。
**37.** 需要在方法内"临时取出字段、处理后放回"时，用 `Option` 占位或 `mem::replace`；不要在 `&mut self` 方法中用 `unsafe` 绕过借用。
**38.** 迭代器返回方法应尽量保留 `zip`、`chunks_exact`、切片迭代器等"自然暴露边界"的形状，让调用者继续利用边界检查消除。
**39.** 方法参数超过 6–7 个时，考虑参数结构体或 builder；如果确实需要多参数，用 `#[expect(clippy::too_many_arguments, reason = "...")]` 显式记录原因。
**40.** 返回 `&mut` 的方法应尽量短小，并在文档中说明调用者获得独占借用期间原对象不可用；不要让 `&mut` 跨越大型控制流。
**41.** `Drop` 实现应只做清理，不应执行可能 panic 或长时间阻塞的操作；需要在析构时报告错误时，用显式 `close()` / `finish()` 方法承担，`Drop` 只做兜底。
**42.** 方法的 `#[doc(alias = "...")]` 用于常见搜索词，帮助用户从旧名称或俗称找到正确 API；不要用它堆砌无关关键词。
**43.** 对"可能返回借用或拥有值"的方法，返回 `Cow` 优于返回 `String` 让调用者决定是否需要拥有；但 `Cow` 的 `ToOwned` 约束会影响泛型调用方，需权衡。
**44.** 方法级 `unsafe fn` 必须有精确的 `# Safety` 文档，只列出调用者必须保证的条件，不要把内部不变量的解释写进去。
**45.** 安全封装 `unsafe` 的方法应在文档中声明"调用此安全方法不会导致 UB"，并在内部注释中说明每个 `unsafe` 块依赖的不变量。
**46.** 返回 `impl Iterator` 的方法如果需要 `Send` / `Sync`，在返回类型上显式加 bound（`+ Send`），不要依赖调用者碰运气。
**47.** `#[track_caller]` 用于 panic 位置应指向调用者而非内部的验证函数；错误返回场景不需要。
**48.** 方法的 `const` 化只在所有操作都允许于 const 上下文时进行；不要为了"可能有用"把含 I/O 或分配的函数标 `const`。
**49.** 比较方法（`PartialEq` / `Ord`）的语义应与类型的不变量一致；如果只有部分字段参与比较，在文档中明确写出，不要让用户猜测。
**50.** 方法名中的 `_unchecked` / `_raw` / `_mut` 等后缀应反映真实的契约差异；不要用命名暗示不存在的安全检查或所有权转移。

### 设计模式级（50 条）

**1.** newtype 用于区分领域含义和集中不变量；内部字段私有，构造函数是唯一入口。
**2.** 智能构造器用于"创建时验证、之后不再重复检查"的类型；构造后类型本身即证明不变量。
**3.** typestate 用于协议阶段或生命周期顺序约束；不要用运行时枚举加 `unreachable!()` 模拟"某些阶段才能调某些方法"。
**4.** typestate 的转移方法应消费旧状态、返回新状态，让编译器强制顺序；需要共享数据时把数据放在泛型载荷中。
**5.** Builder 用于复杂或可失败构造；builder 步骤接收 `self` 返回 `Self`，`build()` 做最终验证。
**6.** 简单不可失败配置用内联 `with_...` 流式 API，不要为每个小结构体创建独立 builder。
**7.** `Default` 用于"合理空值"构造；需要多种起始状态时用具名构造器，不要为同一个类型实现多个 `Default`。
**8.** 枚举用于封闭集合，trait 用于开放扩展；跨 crate 的扩展点用 trait，内部状态机用枚举。
**9.** `#[non_exhaustive]` 用于公共枚举和公开字段 struct，为未来加变体保留 semver 兼容空间；crate 内部不需要。
**10.** RAII 守卫用于"离开作用域时必须执行"的清理；守卫绑定到具名变量（`let _guard = ...`），不要用 `_` 立即析构。
**11.** `Drop` 清理不应承担"必须成功"的语义；关键清理用显式 `close()` / `finish()`，`Drop` 只做兜底，且不 panic。
**12.** `mem::take` / `mem::replace` 是"在 `&mut` 中移动出字段"的标准模式，优先于 `clone` + 赋值。
**13.** 栈上动态分发（`&dyn Trait` 绑定到 `if` 表达式）用于临时统一不同类型，避免 `Box` 分配；它依赖 `let` 初始化中的临时生命周期延长——注意 Edition 2024 已收窄块尾临时值析构顺序（见语句级 32/33），涉及返回引用时需单独审计。
**14.** `Cow` 作为"可能借用或拥有"的返回类型，适合解析、规范化、转换管道中"大多数输入不需要修改"的场景。
**15.** arena 用于自引用树 / 图结构；对外暴露闭包式 API（`with_ast`），让 arena 生命周期不逃逸到调用者。
**16.** 模块默认私有；跨模块内部使用 `pub(crate)`，只在真正对外契约处 `pub`；健全性边界应与模块边界对齐。
**17.** `unsafe` 封装放在尽可能小的私有模块中，对外只暴露安全 API；模块越小，审计面越小。
**18.** 扩展 trait 用于给外部类型添加方法；扩展 trait 应小且专注，方法名避免与标准库未来方法冲突。
**19.** "集合作为智能指针"：`Vec<T>` deref 到 `[T]`，`String` deref 到 `str`；泛型代码需要 `Borrow` / `AsRef` 而不是依赖 deref 方法参与 trait bound。
**20.** 迭代器适配器本身是零成本抽象；不要为了"避免闭包开销"而把清晰的 `filter` / `map` 改写成手动循环。
**21.** `Option` 作为"零或一项集合"参与 `extend` / `chain`，可以在不引入分支的情况下组合可选流。
**22.** 错误类型用枚举建模"失败模式集合"；调用者应能 `match` 而无需解析字符串。
**23.** 库边界用 `thiserror` 暴露结构化错误，应用顶层用 `anyhow` 聚合上下文；不要反过来在库中暴露 `anyhow`。
**24.** 错误链中每一层应添加该层能提供的上下文，不要把底层错误改写成顶层错误而丢失根源。
**25.** 异步 trait 方法直接使用原生 `async fn`（1.75 起稳定）；只有需要 `dyn` 异步分派时才保留 `async-trait` 装箱。
**26.** 插件式架构用 trait object 注册 + 工厂函数；封闭插件集用枚举 + `match` 分派，避免不必要的 `dyn`。
**27.** visitor 模式在 Rust 中优先用枚举 + `match` 实现封闭 AST；真正开放的 visitor 用 trait，但要注意对象安全和遍历顺序契约。
**28.** 状态机用 typestate 表达编译期顺序约束；运行时动态状态转换用枚举，但每次转换后重新验证不变量。
**29.** "让非法状态不可表示"：多个 `Option` 字段的组合如果只有部分组合合法，拆成枚举变体而不是在方法中反复检查。
**30.** 对于"必须有且仅有一个"的资源，用类型系统表达唯一性（newtype 包装 token / 不可 `Clone` 的守卫），不要用运行时引用计数替代所有权设计。
**31.** `Borrow` / `AsRef` 用于泛型代码中接受"拥有或借用视图"；`Deref` 只用于智能指针，不要为普通领域类型实现 `Deref` 来"方便访问字段"。
**32.** trait 的默认方法如果需要调用 `Self: Sized` 的方法，把该默认方法标 `where Self: Sized`，保持 trait 的 dyn 兼容性。
**33.** 对象安全（dyn 兼容）的 trait 不应有泛型方法、返回 `Self` 的方法或关联常量依赖；需要这些时拆分 trait 或改用枚举。
**34.** 依赖注入用泛型参数（静态）或 `&dyn Trait`（动态）；不要在类型内部硬编码具体实现，除非该类型就是该实现的特化。
**35.** 配置结构体用"解析 → 验证 → 不可变"三阶段：反序列化用宽松类型，验证后转为不变量由类型保证的领域类型。
**36.** 跨模块共享的内部状态应通过明确的所有权或消息传递转移，而不是用 `static` + 内部可变性隐藏依赖。
**37.** 需要"全局唯一"的只读初始化数据时用 `LazyLock`（1.80 稳定）替代 `static mut` + 手动初始化。
**38.** 线程间共享可变状态优先 `Arc<Mutex<_>>` / `Arc<RwLock<_>>`；只有在测量表明锁竞争是瓶颈时才引入更细粒度或无锁结构。
**39.** `Send` / `Sync` 的自动推导应信任；需要手动 `unsafe impl` 时，必须附 `// SAFETY:` 解释为什么类型满足线程安全契约。
**40.** 需要"在析构时执行异步清理"时不要依赖 `Drop`；用显式 `async fn shutdown(self)` 承担，`Drop` 只做同步兜底或日志。
**41.** newtype 包装用于在 trait 实现中避开孤儿规则；包装类型应保持薄且零开销，不要引入不必要的间接层。
**42.** 对"零大小标记"类型（typestate token、权限令牌）保持 `Copy` / `Clone` 的语义清晰；需要线性语义时不要 derive `Clone`。
**43.** 工厂函数返回 `impl Trait` 隐藏具体实现；需要调用者命名类型或存储时返回具名枚举 / newtype。
**44.** 组合优于继承在 Rust 中体现为"小 trait + 泛型参数 + 枚举"；不要试图用 trait 继承层次模拟 OOP 类层次。
**45.** 需要"策略在运行时替换"时用 `Box<dyn Strategy>` 或函数指针；策略集合封闭且不常变时用枚举 + `match` 消除间接调用。
**46.** 迭代器适配器可以作为"轻量策略"组合；把可复用的过滤 / 转换逻辑写成返回 `impl Iterator` 的函数，而不是为每种组合新建 trait。
**47.** 对"可能不存在"的依赖用 `Option<Arc<dyn Trait>>`，而不是引入空对象（Null Object）模式；Rust 的 `Option` 比空对象更显式。
**48.** 生命周期标注应尽量局部化；当类型需要多个生命周期参数时，考虑是否可以把其中一个改为拥有型或 `'static` 来简化 API。
**49.** 跨 crate 的公共 trait 应避免"密封 trait"（sealed trait）除非确实需要；密封会阻止下游扩展，属于重大 API 决策。
**50.** 设计模式的选择标准是"让编译器承担检查"而不是"让代码看起来像经典 OOP 模式"；任何需要大量运行时断言来维持的模式，应优先考虑类型级表达。

### 项目级（50 条）

**1.** 新项目使用 Edition 2024（Rust 1.85+）；需要最大生态兼容性时可用 Edition 2021。
**2.** `Cargo.toml` 显式声明 `rust-version`，并在 CI 中用最低版本工具链实际构建，验证 MSRV。
**3.** MSRV 提升按社区惯例用次版本号 bump 传达（1.1.0 → 1.2.0），并在 CHANGELOG 显著标注。
**4.** Workspace 根 `[workspace.dependencies]` 统一依赖版本；成员用 `{ workspace = true }` 继承，不要重复版本字符串。
**5.** 1.99 + Edition 2024 起，workspace 成员可以覆盖继承依赖的 `default-features`；更早工具链 / edition 下成员级关闭会被忽略——跨 MSRV 时注意此差异。
**6.** Edition 2024 的包默认 `resolver = "3"`（MSRV 感知解析）；**虚拟 workspace（无 `[package]`）必须显式设置 `resolver = "3"`**；解析差异只在声明了 `rust-version` 时体现。
**7.** 库 crate 的 `Cargo.toml` 中 `edition` 和 `rust-version` 应同时存在，且 `rust-version` 不低于实际使用 API 所需的最低版本。
**8.** 单元测试与实现同文件 `#[cfg(test)] mod tests`；集成测试放 `tests/`；这是工具链和 IDE 的事实标准布局。
**9.** 异步测试用 `#[tokio::test]`（或对应执行器的测试属性），不要手动 `block_on` 包裹整个测试体。
**10.** 属性测试用 `proptest` 覆盖解析器、序列化往返、规范化和状态机不变量；新项目优先 `proptest`，已有 `quickcheck` 时不必强行迁移。
**11.** 性能基准用 `criterion`（稳定工具链）而不是 nightly `#[bench]`；基准应保存在 `benches/` 并设置 `harness = false`。
**12.** 性能回归风险明确或性能是需求时用 `criterion` 基准，并保存 baseline 供 CI 比较；不要凭感觉判断"更快"。
**13.** 测试执行器优先 `cargo-nextest`，尤其是 workspace 级和多特性组合；CI 中可分离快测试与慢测试。
**14.** 依赖外部服务的测试用 Cargo feature 隔离，默认 `cargo test` 不启动数据库、消息队列或网络服务。
**15.** `mockall` 用于隔离接口依赖；只在依赖确实难以在测试中构造或速度不可接受时使用，不要用 mock 替代真实集成测试。
**16.** 公开 API 的文档注释包含：用途、参数、返回值、错误条件、panic 条件（若有）和可运行示例；示例是编译期测试。
**17.** `#![deny(missing_docs)]` 用于库 crate 的公共项；二进制 crate 和内部模块不需要逐项文档。
**18.** `#[doc(alias = "...")]` 用于常见旧称或俗称，帮助搜索；不要用它替代真正的重命名或弃用说明。
**19.** 模块组织按"领域职责"而不是"文件类型"划分；禁止 `utils` / `common` / `misc` / `types` / `traits` / `enums` 式目录。
**20.** 公共 API 的模块路径应稳定；用 `pub use` 重导出扁平化接口，但内部模块结构可以独立演进。
**21.** 库 crate 的 `lib.rs` 只做重导出和顶层文档，不承载大量实现；实现放在子模块中。
**22.** 二进制 crate 的 `main.rs` 只做参数解析、初始化、调用库入口和错误渲染；业务逻辑放在库中以便测试。
**23.** 错误类型在 `error.rs` 或域模块中集中定义；不要在每个函数中临时拼装字符串错误。
**24.** 特性（feature）应是可加的，默认特性保持最小；不要让"关闭默认特性"导致 API 不可用，除非该 API 明确依赖该特性。
**25.** 特性组合应在 CI 中测试：`--no-default-features`、`--all-features` 至少各跑一遍，防止条件编译漂移。
**26.** `#[cfg(test)]` 辅助代码不要泄漏到非测试构建；测试专用 trait 实现放在 `cfg(test)` 模块中。
**27.** 项目级 lint 策略放在 workspace `Cargo.toml` 的 `[workspace.lints]` 中，不要散落 `#![allow]`。
**28.** 库的公共 API 变更用 `cargo-semver-checks` 对照最近发布标签检查；人工审查容易漏掉 trait 实现移除和泛型约束收紧。
**29.** `cargo-public-api` 或 rustdoc JSON 用于审查公共 API 差异；发布前确认没有意外暴露内部类型。
**30.** 基准和性能敏感测试使用 `--release` 构建；debug 构建的迭代器密集代码开销不能代表真实性能。
**31.** `criterion` 基准中 `black_box` 用于阻止编译器把待测计算优化掉；不要在没有 `black_box` 的情况下比较微小差异。
**32.** 项目中的 `unsafe` 代码清单应可枚举；CI 中至少对含 `unsafe` 的 crate 跑 Miri 任务。
**33.** `unsafe` 封装模块用 `pub(crate)` 而不是 `pub`，除非安全 API 确实需要对外；审计面应尽量小。
**34.** 文档中的 `# Safety` 章节只用于 `unsafe fn` 和公开的 unsafe trait 方法；安全函数不需要 `# Safety`。
**35.** 项目 README 或 `CONTRIBUTING` 中写明 MSRV、Edition、CI 检查项和本地等价命令；新贡献者应能复制命令复现 CI。
**36.** 测试中的错误传播用 `?` 和 `.ok_or("reason")?`，不要为了"测试里方便"而 `unwrap()`；测试代码也应遵守错误处理约定。
**37.** 快照测试用于稳定的序列化格式、CLI 输出和错误消息；快照更新应经过 review，而不是 CI 中自动接受。
**38.** 测试覆盖率用 `cargo-llvm-cov` 等工具作为参考指标，不要为追求行覆盖率而写无断言测试。
**39.** 集成测试中的临时目录和资源用 RAII 守卫清理；不要依赖测试进程退出时的手动清理。
**40.** 项目级 `rustfmt.toml` 只调整真正有争议的选项；默认格式是社区共识，大范围偏离会增加 review 摩擦。
**41.** `clippy.toml` 用于项目特定的 `disallowed_methods` / `disallowed_types` / `msrv`；这些配置应反映架构约束，而不是复制模板。
**42.** `#[expect(lint, reason = "...")]` 用于局部例外；裸 `#[allow]` 应被 CI 拒绝（`allow_attributes_without_reason`）。
**43.** 项目中的 `unsafe` 块每一处都有 `// SAFETY:`；评审时把"没有 SAFETY 注释的 unsafe"视为阻塞项。
**44.** 库的 `Cargo.toml` 中 `keywords` / `categories` / `description` 是发布元数据，不是装饰；它们影响 crates.io 可发现性。
**45.** 项目级 feature flag 命名用 `kebab-case`，并在文档中列出每个 feature 的作用和默认状态。
**46.** 使用 `cargo-machete` 或 `cargo-udeps` 定期检查未使用依赖；删除未使用依赖比保留"可能有用"的依赖更安全。
**47.** 项目中的 `build.rs` 只做必要的代码生成和链接配置；不要在其中执行网络请求或依赖未固定版本的外部工具。
**48.** 过程宏 crate 与使用它的 crate 分开；过程宏的编译成本不应拖慢主 crate 的迭代循环。
**49.** 项目级并发测试用 `loom` 对关键同步原语做模型检查；不是所有代码都需要，但自定义无锁结构应在 CI 中跑 `loom`。
**50.** 项目的 `CHANGELOG` 按"新增 / 变更 / 弃用 / 移除 / 修复 / 安全"分类；公共 API 的弃用先用 `#[deprecated]` 标注至少一个 minor 版本再移除。

### 工程级（50 条）

**1.** CI 固定顺序：`cargo fmt --check` → `cargo clippy -- -D warnings` → `cargo test` → 文档构建；任何一步失败即阻塞合并。
**2.** Clippy 在 CI 中用 `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`，覆盖测试、示例和 bench。
**3.** lint 级别在配置中保持 `warn`，只在 CI 边界用 `-D warnings` 提升为错误；这样本地开发不被阻塞，合并仍严格。
**4.** `clippy::pedantic` 设为 `warn`，然后 `allow` 项目明确拒绝的噪音 lint；不要全局 `deny` 全部 pedantic。
**5.** 不要启用全部 `restriction` lint；restriction 是"可能有用但通常过于严格"的集合，应按项目需要挑选。
**6.** `#[expect]` 优于 `#[allow]`：`expect` 在 lint 不再触发时会提醒你移除过期例外；`allow` 会静默留下无用豁免。
**7.** CI 中 `cargo build` / `cargo test` 使用 `--locked`，防止 CI 解析出与 `Cargo.lock` 不同的依赖版本。
**8.** 提交 `Cargo.lock`：二进制 crate 必须提交；库 crate 也建议提交以便 CI 可复现，尽管下游不依赖它。
**9.** `cargo-deny` 管理许可证 allow/deny、banned crate、安全公告和来源策略；`deny.toml` 进入版本控制。
**10.** `cargo-audit` 与 `cargo-deny check advisories` 使用同一 RustSec 数据源，**二选一即可**；cargo-deny 额外覆盖许可证 / bans / sources 策略，团队通常统一用 cargo-deny，避免重复扫描。
**11.** 供应链工具链包括 `cargo-vet` 做人工审计、`cargo-outdated` 检查过期依赖、`cargo-msrv` 验证最低版本；按项目风险选择，不要一次全上。
**12.** CI 中固定工具链版本（`rust-toolchain.toml` 或 CI matrix 显式版本），不要让"latest stable"自动漂移破坏构建。
**13.** CI matrix 至少覆盖 MSRV 和当前 stable；对 `no_std` 或特定 target 的支持，增加对应 target 构建。
**14.** `cargo fmt --all -- --check` 在 CI 中运行；不要只在 pre-commit hook 中运行，hook 可以被跳过。
**15.** 本地 `pre-push` 可以做快速 smoke（fmt + clippy + 部分测试），但完整 CI 仍必须独立运行，不能依赖本地 hook。
**16.** 缓存策略：缓存 `~/.cargo/registry` 和 `target/` 的 key 应包含 `Cargo.lock` 哈希；不要缓存整个 `target/` 而不区分 profile。
**17.** 需要注入 rustflags 时用 `CARGO_ENCODED_RUSTFLAGS`（单元分隔符编码，避免空格转义问题）或 `config.toml`；注意 `RUSTFLAGS` 与 `target.*.rustflags` 互斥，且指定 `--target` 时不作用于构建脚本 / 过程宏——不要假设它"全局更可控"。
**18.** Release 构建开启 LTO（`lto = true` 或 `"thin"`）和 `codegen-units = 1` 做最终产物优化；开发构建保持默认以维持编译速度。
**19.** 发布 profile 保留 `debug = true` 或至少 line-tables，以便生产 profiling 可读；完全剥离符号的二进制无法做火焰图。
**20.** 性能对比必须用 `--release`；debug 构建的 `clone`、迭代器、边界检查开销与 release 不成比例。
**21.** 性能工作流：`cargo-flamegraph` / `perf` 定位热点 → `criterion` 微基准验证 → 保存 baseline 在同环境对比；共享 runner 上控制噪声，不对微小差异下结论。
**22.** AI 生成代码按同等标准审查：LLM 为绕过借用检查器易捏造生命周期、滥用 `transmute` / `clone` / `unsafe`；AI 产出的 `unsafe` 一律人工审计 + Miri 验证，CI 不得豁免（详见附录 A）。
**23.** Miri 任务对含 `unsafe` 的 crate 定时运行（nightly）；Miri 能捕获普通测试难以触发的未定义行为。
**24.** 文档构建（`cargo doc --no-deps`）在 CI 中开启 `-D rustdoc::broken_intra_doc_links`，防止文档链接腐烂。
**25.** `cargo-semver-checks` 在发布前以最近 tag 为基线运行；不要等下游报告破坏性变更后再补检查。
**26.** 发布流程中用 `cargo publish --dry-run` 验证打包内容；确保 `include` / `exclude` 没有遗漏许可证、README 或必要资源。
**27.** 每个发布 tag 对应 `Cargo.toml` 中的版本号；不要先打 tag 再改版本，导致 crates.io 与 git tag 不一致。
**28.** 依赖策略：最小化直接依赖；新依赖的引入需要理由，不能仅因"代码更短"自动采纳。
**29.** 对重复功能的依赖（两个 crate 做同一件事）选一个并统一；不要因为不同模块各自方便而引入语义重叠的依赖。
**30.** `default-features = false` 在不需要默认功能时显式关闭；但要注意关闭后可能需要手动启用必要特性，并在 CI 中测试该组合。
**31.** 工作区成员的 `Cargo.toml` 不重复 `[profile.*]`；profile 只在 workspace 根定义，成员级 profile 会被忽略并产生警告。
**32.** CI 中对 `--all-features` 和 `--no-default-features` 各跑一遍 clippy/check；只测默认特性会漏掉条件编译分支。
**33.** Rust 版本升级（如 1.99 → 1.100）作为独立 PR，只做工具链和 lockfile 变更；不要在同一次变更中混入业务逻辑，以便定位新 lint 或行为变化。
**34.** 新 Rust 版本带来的新 Clippy lint 可能在 `-D warnings` 下立刻阻塞 CI；升级 PR 中预留修复这些 lint 的时间，不要临时全局 `allow`。
**35.** CI 中设置 `RUST_BACKTRACE=1` 用于测试失败诊断，但不要在发布产物中默认开启（泄露内部路径）。
**36.** 使用 `cargo-nextest` 时配置 `[profile.ci]` 的 `retries` 只用于 flaky 测试，不要用重试掩盖真正的竞态或环境问题。
**37.** 测试并行度在 CI 中可配置；资源密集型测试（大内存、端口绑定）应串行或标记为单独 job，避免随机失败。
**38.** 构建缓存不要把 `target/` 跨不同 Rust 版本共享；编译器内部格式变化可能导致缓存失效或奇怪错误。
**39.** `Cargo.lock` 的变更在 PR 中单独可见；依赖升级与业务变更分开 review，便于审计供应链变化。
**40.** `cargo-vet` 的审计记录进入版本控制；新依赖引入时，要么复用已有审计，要么显式记录未审计原因。
**41.** CI 中运行 `cargo tree --duplicates` 检查同一 crate 的多个版本；重复版本不总是错误，但应有意识地接受。
**42.** 对 `no_std` 目标使用 `cargo build --target thumbv7em-none-eabi`（或对应 target）作为 CI job，防止意外引入 `std` 依赖。
**43.** 跨平台 CI 至少覆盖 Linux + 一个非 Linux 目标（Windows 或 macOS）；平台特定代码路径需要对应 runner。
**44.** 文档示例中的 `no_run` / `ignore` 应附原因；大量 `ignore` 会让文档示例失去编译检查价值。
**45.** `cargo package` 在 CI 中对库 crate 运行，验证打包后的 crate 能独立构建；路径依赖或缺失文件会在这一步暴露。
**46.** 发布前检查 `Cargo.toml` 的 `license` / `license-file` 与仓库 LICENSE 一致；`cargo-deny` 的许可证策略也应覆盖自身。
**47.** 二进制产物的符号剥离与 `debug` 信息保留策略按用途分开：发布包剥离符号，profiling 构建保留行表。
**48.** CI 的 `cargo clippy` 和 `cargo test` 使用同一组 feature flags；不要让 clippy 检查默认特性而测试检查全部特性，导致覆盖漂移。
**49.** 工作区中过程宏 crate 的 `proc-macro = true` 与普通库分开；过程宏的依赖不应传播到运行时依赖图。
**50.** 工程级原则：**先测量，再优化；先清晰，再微调**。任何"为了性能"牺牲可读性的变更，都应附带基准数据说明收益和适用条件；没有测量的优化只是把成本换了个地方。

---

## 第二部分 · 重构执行手册（人类与 AI Agent 通用）

> 本部分是重构项目的可执行流程。每个阶段引用第一部分对应条目作为检查清单；**阶段禁止跳过或合并**，每阶段独立编译、独立验证、独立提交（建议一阶段一 PR，基线打 tag 以便回滚）。

### 2.0 操作约束（最高优先级）

1. **Todo 先行**：写代码前，把下方六阶段展开成可勾选列表，每项标注验收条件，输出给用户确认；执行中逐项更新。
2. **命令必须设超时**（速查表见第四部分）；优先 `cargo check` 替代 `cargo build`，优先 `-p <crate>` 单 crate；超时后先判断"仍在编译"还是"真卡住"，不盲目重试。
3. **落笔前通读**：现有项目结构、`Cargo.toml`、所有 `unsafe` 块、模块组织方式。伪代码只表达契约，具体类型名 / 模块路径以项目实际为准。

### 2.1 `unsafe` ≤ 0.5% 的口径

- **geiger 的 `Ratio` 输出不是"unsafe 占比"**：`--output-format Ratio` 存在（另有 Ascii / GitHubMarkdown / Json / Utf8），但其 `x/y` 含义是"构建实际用到的 unsafe 数 / crate 中发现的全部 unsafe 数"，是**计数口径**，不是 unsafe 代码占全部代码的比例。
- **两种可审计口径，报告必须写明选了哪种**：
  - **口径 A（计数）**：用 geiger 的 Json 报告中本项目 crate 的 unsafe 函数（或表达式）数 ÷ 总函数（或表达式）数。
  - **口径 B（行数）**：unsafe 块内行数 ÷ 项目自身总代码行数（用 tokei + 脚本统计）。
- **只统计本项目 crate**：geiger 会扫描整个依赖树；用 `-p` 指定根 crate 并只取根行数据，依赖的 unsafe 单独报告，不计入 0.5%。
- **豁免机制**：FFI / 平台绑定所必需且已安全封装的 unsafe 可保留，但须在报告中逐条列出并说明理由。不追求"零 unsafe"。

### 2.2 六阶段执行清单

**阶段 1 · 基线审计（只读，不改代码）**
- [ ] `cargo geiger --output-format Ratio`（或 Json），按 2.1 口径记录本项目 unsafe 占比与依赖概况。
- [ ] `cargo clippy --all-targets --all-features`，按类别统计告警（correctness 默认 deny；suspicious/style/complexity/perf 默认 warn；pedantic/restriction/nursery 默认 allow），产出坏味道初版清单。
- [ ] 目录审计：列出所有 `mod.rs`、`utils/common/misc` 命名、按类型划分的目录。
- [ ] 列出所有 `unsafe` 块及位置，标注是否已有 `// SAFETY:`。
- **验收**：三份基线报告（unsafe 占比、坏味道清单、目录问题清单）。对应清单：语句级 28、项目级 32/43。

**阶段 2 · 测试防护网（只加测试，不改实现）**
- [ ] 为缺少测试的核心路径补特征测试（characterization tests）：快照 / 黄金值锁定当前行为。
- [ ] 库 crate 记录 `cargo semver-checks` 与 `cargo public-api` 基线。
- **验收**：待重构模块均有行为锁定测试；基线文件入库。对应清单：项目级 10/37、工程级 25。

**阶段 3 · Edition 2024 迁移**
- [ ] 确认 git 干净、MSRV ≥ 1.85；在旧 edition 下 `cargo fix --edition`，人工审查 diff。
- [ ] 逐项完成第三部分迁移审计表（RPIT、临时作用域、`unsafe extern`、`static mut`、`env::set_var` 等）。
- [ ] 改 `edition = "2024"`；虚拟 workspace 显式 `resolver = "3"`；`cargo check` + 全量测试通过。
- [ ] 按最小化规则重构 unsafe 块：只包裹真正不安全的操作；优先小安全函数包装小 `unsafe {}`；共享完全相同前置条件的连续操作可合块；每块 `// SAFETY:`。
- **验收**：check/test 通过；unsafe 占比 ≤ 0.5%（口径已记录）；每块有 SAFETY。对应清单：语句级 28–35、块级 12–19。

**阶段 4 · 模块与目录重构**
- [ ] 新代码禁止 `mod.rs`，采用 `foo.rs` + `foo/bar.rs`；现有 `mod.rs` 逐模块迁移。
- [ ] 按领域组织（示例见 2.3），消除 `utils` 类命名；依赖方向单向：`ui → theme/domain → services`，领域层不反向依赖 UI。
- [ ] `main.rs` 瘦身为薄壳；收敛 `pub` 为 `pub(crate)`。
- [ ] 每迁移一个模块跑 `cargo check -p <crate>`。
- **验收**：目录合规；check 通过；现有功能手动验证通过。对应清单：项目级 19–22、设计模式级 16/17。

**阶段 5 · 设计模式评估与选择性重写**
- [ ] 逐功能点填写 2.4 评估表；对"建议重写"项先确认测试覆盖，再重写。
- [ ] 策略层（如 `ThemeStyles`）：评估 `Box<dyn>` 是否必要，但**不破坏"换主题只换实现"的可替换性**；不为消除 `dyn` 而消除 `dyn`。
- **验收**：评估表完整；重写项有测试；可读性结论有理由。对应清单：方法级 7/9/14、设计模式级全部。

**阶段 6 · 坏味道清理与最终报告**
- [ ] `cargo clippy --fix` 自动修可修项，人工处理其余；定向审计 `unwrap()`、过度 `.clone()`、不必要的 `Rc/Arc/RefCell`。
- [ ] 最终报告：unsafe 前后对比（同口径）、Clippy 告警前后对比、目录变更清单、模式评估结论、2024 特性利用清单。
- **验收**：报告完整；unsafe ≤ 0.5%；clippy 无 correctness/suspicious 告警；全量测试 + 快照零意外 diff。

### 2.3 目录结构参考（GUI/iced 类项目示例，按项目实际调整）

```
src/
├── main.rs / lib.rs   # 薄壳：启动、组装、错误渲染
├── theme/             # tokens、ThemeStyles、ThemeSource
├── domain/            # 领域状态，无 UI 框架依赖
├── ui/                # view、组件、theme_adapters
├── services/          # IO 抽象：DocumentService、SettingsStore
└── actions/           # Action、Command
```

### 2.4 模式评估表与可读性判据

每个功能点产出五栏：**功能点 | 当前实现方式 | 候选 Rust 模式（适用/不适用/有条件适用）| 可读性结论（降低/持平/升高 + 理由）| 建议（重写/保持/先补测试再重写）**。

候选模式与风险速查：Newtype（低风险，过多包裹增加解包噪音）、Builder（简单类型用 `Default` + 结构体更新语法更简洁）、RAII guard（`Drop` 不可依赖关键逻辑）、`Box<dyn Trait>`（优先泛型，除非动态分发必要）、泛型 + bounds（复杂时 `where` 更可读）、enum 状态机（优于 struct + 多个 Option）、`mem::take/replace`（优于 clone）。

> **可读性总判据**：一个模式让**调用方**写更少代码、让**实现方**意图更明显、且不引入额外 trait/泛型层级，则可读性提升；只为"用模式"而增加间接层，应拒绝。经典 GoF 模式不照搬：Strategy 就是 trait，YAGNI 优先。

坏味道报告每条必须标注：**位置、类别、建议修复方式、是否可自动修（`cargo clippy --fix`）**；并包含 Clippy 不覆盖的人工项（非测试 `unwrap()` 滥用、过度 clone、不必要共享、`utils` 式命名）与 pedantic 级清单。

---

## 第三部分 · Edition 2024 迁移专章

### 3.1 迁移流程

1. 确认 MSRV ≥ 1.85、git 工作区干净、测试全绿。
2. 旧 edition 下 `cargo fix --edition`（workspace 可逐 crate），**人工审查每一处 diff**。
3. 完成 3.2 审计表——`cargo fix` 只做机械修复，**不能证明 FFI 签名、符号导出、裸指针操作的安全性**。
4. 改 `edition = "2024"`；虚拟 workspace 显式 `resolver = "3"`（MSRV 感知解析仅在声明 `rust-version` 时生效）。
5. `cargo check` + 全量测试 + 快照比对；锁文件变更单独 review。

### 3.2 破坏性变更审计表

| 变更 | 潜在影响 | 动作 |
| :--- | :--- | :--- |
| RPIT 生命周期捕获 | `impl Trait` 隐式捕获所有作用域内生命周期，借用检查行为改变 | 检查全部 RPIT 函数；需要时 `use<..>` 精确控制（勿过度收窄，见语句级 38） |
| `if let` / 尾表达式临时作用域收窄 | 锁、守卫、借用可能比旧版更早 drop | 审计依赖临时值寿命的代码；优先重构数据流而非 clone |
| `unsafe extern` 块 | `extern` 必须写 `unsafe extern` | 机械迁移 + 确认 FFI 边界安全 |
| `unsafe` 属性 | `no_mangle` / `export_name` / `link_section` 须写 `#[unsafe(...)]` | 机械迁移 |
| `static mut` 引用 | 默认 deny | 用 `OnceLock` / `LazyLock` / `Mutex` / `Atomic` 替代 |
| `unsafe_op_in_unsafe_fn` | 默认 warn | `unsafe fn` 内部补显式 `unsafe {}`；CI 提升为 deny |
| `env::set_var` / `remove_var` | 2024 下为 `unsafe fn`（多线程环境竞态） | 移到单线程初始化阶段，或改用显式配置传递 |
| never type fallback | fallback 流入 unsafe 触发内建 lint | 审计泛型 `?` 链与 `Result` 推断，必要时显式标注类型 |
| match ergonomics 保留 | 某些 `mut`/`ref` 模式组合被禁止 | 按编译错误逐一修复，通常无行为变化 |
| `gen` 关键字保留 | 同名标识符编译失败 | 重命名或 `r#gen` |
| prelude 与 boxed 迭代 | `Future`/`IntoFuture` 进 prelude 可能引发方法歧义；boxed slice `.into_iter()` 按值迭代（1.99 又新增 `Box<[T; N]>` 的 `IntoIterator`） | 审计 `.into_iter()` 调用点与 trait 方法解析 |
| 宏 `expr` 片段 | 2024 的 `expr` 额外匹配 `const {}` 与 `_` | 审计宏规则是否需要 `expr_2021` |

### 3.3 可主动利用的特性（按收益取用，不为用而用）

- **Edition 2024**：let chains（1.88 稳定，仅 2024）压平嵌套；precise capturing `use<>` 管理 RPIT 借用；更严格 unsafe 规则本身就是一次免费审计。
- **1.85–1.99 版本特性**（与 edition 无关）：AFIT（1.75）、`LazyLock`（1.80）、`#[expect]`（1.81）、`array_chunks`（1.77）、`substr_range`/`subslice_range` 与 `NumBuffer`/`algebraic_*`（1.98）、1.99 批次（`Vec::into_parts`、`Box::into_non_null`、`retain_back`、`from_utf8_lossy_owned`、C 变参定义 + `VaList`、裸指针布局查询、`fs::set_times`、`#[unsafe(naked)]`）。

### 3.4 截至 1.99 仍未稳定（勿抢跑）

`gen` 块 / `gen fn`（关键字已保留，功能仍在 nightly）、`AsyncIterator`/`Stream`（继续用 `futures`/`tokio-stream` 生态）、async drop、specialization、coroutines。

---

## 第四部分 · 工具链与 CI 参考

### 4.1 命令与超时

| 命令 | 建议超时 |
| :--- | :--- |
| `cargo check`（首次/大改） | 300–600 s |
| `cargo check`（增量）/ `cargo clippy` | 120–180 s |
| `cargo build` / `cargo run` / `cargo nextest run` | 300 s |
| `cargo geiger` / `cargo fix --edition` | 120–300 s / 300 s |
| `cargo doc` / `cargo semver-checks` | 180–300 s / 300–600 s |
| Miri（`cargo +nightly miri test`） | 600–1800 s |
| 普通 shell 命令 | 30–60 s |

### 4.2 CI 门禁顺序

`fmt --check` → `clippy --locked --workspace --all-targets --all-features -- -D warnings` → `nextest run --locked` → `doc`（deny broken intra-doc links）→ feature 矩阵（`--no-default-features` / `--all-features` 各跑 check+clippy+test）→ MSRV job + stable job + 跨平台 job → 定时/条件任务：Miri（含 unsafe 的 crate）、geiger 占比门禁、`cargo deny check`、`cargo tree --duplicates`、loom（自定义无锁结构）→ 发布前：`semver-checks`、`cargo package` / `publish --dry-run`、许可证一致性。

### 4.3 工具矩阵

| 用途 | 工具 |
| :--- | :--- |
| lint / 格式 | clippy（约 800 条 lint）、rustfmt |
| 测试 | nextest、proptest、mockall、insta（快照）、loom、Miri |
| unsafe 审计 | cargo-geiger（计数口径，支持 `--forbid-only` 快扫、`--include-tests`） |
| 供应链 | cargo-deny（advisories+licenses+bans+sources，与 cargo-audit 二选一）、cargo-vet、cargo-outdated |
| API 兼容 | cargo-semver-checks、cargo-public-api |
| 性能 | criterion（`black_box`）、cargo-flamegraph / perf |
| 依赖卫生 | cargo-machete / cargo-udeps、cargo-msrv |
| 覆盖率 | cargo-llvm-cov（参考指标，不追行覆盖率） |

### 4.4 workspace 配置要点

`[workspace.dependencies]` 统一版本；`[workspace.lints]` 集中 lint 策略（成员 `[lints] workspace = true`）；`[profile.*]` 只在根定义；release 开 `lto = "thin"` + `codegen-units = 1` + 保留 line-tables；`Cargo.lock` 入库；`rust-toolchain.toml` 固定版本；升级工具链独立 PR。

---

## 附录 · AI / Agent 协作守则（2026 年基线）

1. **Todo 先行、逐项确认**：Agent 必须先输出带验收条件的任务分解，经用户确认后执行；禁止跳过或合并阶段。
2. **API 存在性核验**：AI 引用的每个版本相关 API，以官方发布说明 / docs.rs 为准。
3. **AI 产出的 `unsafe` 零信任**：LLM 为绕过借用检查器易捏造生命周期、滥用 `transmute`；AI 生成或修改的 unsafe 必须人工审计 + Miri，CI 不豁免。
4. **依赖防幻觉（slopsquatting）**：AI 建议的每个依赖名核实其在 crates.io 的存在性、维护者与下载量后再引入；新依赖一律走工程级 28 的准入理由。
5. **禁止批量重写**：AI 单次改动限定在一个模块 / 一个阶段内，保持可增量编译、可独立回滚；diff 超出约定范围即拆分。
6. **AI 的 diff 按人类同等标准 review**：格式、lint、测试、SAFETY 注释、行为不变，一项不少；"AI 写的"不是降低标准的理由。

---

## 结语

这份文档的三层结构对应三种使用节奏：**第一部分**是随查随用的分层检查清单；**第二部分**是一次性重构项目的执行剧本；**第三、四部分与附录**是版本基线与工具参考。每次只改一个层面、保持测试通过、用证据修正文档——包括修正这份文档自己。
