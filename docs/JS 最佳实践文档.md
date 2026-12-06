# Node.js / TypeScript / JavaScript / CommonJS 最佳实践文档

**基线**：Node.js 24 LTS（Active LTS 至 2026-10）或 26 · TypeScript 5.8+（`erasableSyntaxOnly` 基线）/ 6.x · ESM-first，CommonJS 作为互操作与遗留场景 · 2026-11

---

## 卷首 · 总纲与红线

### 五条元原则

1. **先测量，再优化；先清晰，再微调**。没有基准数据的“更快”只是把成本换了个地方。
2. **让类型系统承担检查**。需要大量运行时断言维持的设计，优先考虑可辨识联合与穷尽检查。
3. **`any` 是债务，不是便利**。每一个 `any` 都是一份需要在未来某处偿还的类型债。
4. **行为不变优先于风格**。重构不改对外行为，风格服从可读性，可读性服从正确性。
5. **不抢跑**。只在稳定特性上构建；实验性能力（`--experimental-test-coverage`、`node:test` 的 watch 模式、TypeScript 装饰器等）不进生产基线，除非有明确的退出条件。

### 层级用途

| 层级 | 使用时机 |
| :--- | :--- |
| 语句级 / 块级 | 日常 code review 检查项 |
| 方法级 | 函数签名、类型设计、异步契约评审 |
| 设计模式级 | 类型 / 模块 / 格式边界决策 |
| 项目级 | `package.json`、测试策略、monorepo 结构 |
| 工程级 | CI、供应链、发布流程 |

### 硬性红线

- 禁止一次性重写整个项目；所有改动可独立测试、可独立回滚。
- 禁止在没有测试覆盖时大规模修改核心逻辑；先补特征测试锁定行为，再重构。
- 禁止为追求风格改变对外行为；每步前后现有测试必须通过。
- 提交的代码不得包含无说明的 `any`、非测试路径的 `@ts-ignore`、或在生产 `dependencies` 中引入仅开发用的包。
- 方案与现有正确实现冲突时，以现有行为为准并记录偏差。

---

## 第一部分 · 分层清单 300 条

### 语句级（50 条）

**1.** 默认使用 `const`；只有在明确需要重新赋值时才用 `let`，永远不用 `var`。
**2.** 使用 `===` / `!==`，不使用 `==` / `!=`；唯一例外是与 `null` 的同时比较（`x == null` 同时匹配 `null` 和 `undefined`）。
**3.** 对象和数组解构只取需要的字段；不要为“可能有用”解构出未使用的变量。
**4.** 可选链 `?.` 只用于“缺失是合法状态”的场景；如果缺失意味着 bug，用显式检查让失败更早、更明显。
**5.** `??` 用于“左侧为 `null` 或 `undefined` 时取右侧”，`||` 用于“左侧为假值时取右侧”；两者语义不同，不要混用。
**6.** `??=` 用于“仅当当前值为 `null`/`undefined` 时赋值”，替代 `if (x == null) x = y`。
**7.** 类型导入一律使用 `import type` / `export type`；`verbatimModuleSyntax: true` 下省略会导致构建失败，且运行时的类型导入会崩溃。
**8.** 不写 `import * as ns` 除非确实需要命名空间对象；优先命名导入，让 tree-shaking 和依赖关系可见。
**9.** `export default` 不作为主要 API 面；CJS 消费者 `require()` 得到的是模块命名空间而非 default，默认导出在双格式包中行为不一致。
**10.** 使用 `satisfies` 在保留推断的同时验证形状；不要在“需要推断”的地方强行写类型标注丢失窄化。
**11.** 对象字面量作为参数时，优先具名属性而非位置参数；超过两个参数的函数调用应当能通过属性名自文档化。
**12.** 数值分隔符用于长数字（`1_000_000`），但不要在 ID、版本号或需要精确匹配外部格式的字面量中使用。
**13.** `Array.prototype.at()` 用于“从末尾访问”的意图表达；负索引只在明确需要末尾语义时使用。
**14.** `Object.hasOwn(obj, key)` 替代 `obj.hasOwnProperty(key)`，避免原型链上的同名方法被覆盖或对象没有原型的情况。
**15.** `structuredClone()` 用于需要深拷贝且值可结构化克隆的场景；函数、类实例、DOM 节点等不可克隆值必须在设计层面排除。
**16.** 正则字面量优先于 `new RegExp()`，除非模式是动态构造的；动态构造时对用户输入做转义。
**17.** `String.prototype.replaceAll()` 用于字面量全局替换；需要复杂模式时才用带 `g` 标志的正则。
**18.** `Array.prototype.includes()` 优先于 `indexOf() !== -1`；后者的意图需要读者二次翻译。
**19.** 模板字符串只在需要插值时使用；纯静态拼接用普通字符串，避免不必要的模板解析。
**20.** 数字格式化用 `Intl.NumberFormat`，不要手写千分位拼接；货币、百分比、单位同理。
**21.** `Promise.resolve().then()` 不用于“让出事件循环”；明确需要宏任务时用 `setImmediate` / `setTimeout`，需要微任务时 `queueMicrotask`。
**22.** 条件表达式嵌套不超过两层；超过时提取为具名函数或提前返回。
**23.** `switch` 分支必须 `break` / `return` / `throw`；依赖 fallthrough 时用注释显式声明 `// falls through`。
**24.** 可辨识联合的 `switch` 不使用 `default` 兜底；用 `never` 穷尽检查让新增变体时编译器强制更新所有分支。
**25.** 对象属性访问优先点号（`obj.key`）；只有键是动态的、或类型明确为索引签名时才用方括号。
**26.** 数组遍历中不需要索引和返回值时用 `for...of`，不用 `forEach` 传入 async 回调（`forEach` 不会等待）。
**27.** 需要索引时用 `entries()`：`for (const [i, x] of arr.entries())`，避免手动维护计数器。
**28.** 空值合并与可选链可以组合（`a?.b ?? fallback`），但链条过长时提取中间变量，让每一步的“可能缺失”可见。
**29.** `Object.freeze()` 用于“编译期无法表达但运行时必须不可变”的配置对象；日常不可变性优先由 `readonly` / `as const` 在类型层表达。
**30.** `as const` 用于让字面量类型窄化；不要用它替代真正的运行时校验。
**31.** 日期构造优先 `new Date(isoString)` 或库；`new Date(year, monthIndex, ...)` 的月份从 0 开始，是常见 off-by-one 来源。
**32.** `parseInt()` 始终传第二个参数（基数 10），除非明确需要其他进制。
**33.** 浮点比较不使用 `===`；需要精确十进制时用整数或 decimal 库，需要近似比较时定义 epsilon。
**34.** 错误对象优先 `new Error(message, { cause })` 串联根因；不要只抛字符串。
**35.** `try` 块只包裹可能抛出的操作；把无关语句放进 `try` 会混淆“哪一行失败”。
**36.** `catch` 绑定默认 `unknown`（`useUnknownInCatchVariables`）；使用前收窄为 `Error` 或自定义错误类型。
**37.** `finally` 只用于清理；不要在 `finally` 中 `return` 或 `throw`，它会吞掉或覆盖原始错误。
**38.** 动态 `import()` 用于代码分割或按需加载；静态可分析的部分不要用动态导入破坏 tree-shaking。
**39.** `#private` 字段用于真正的内部状态；`_` 前缀只是约定，不是强制边界。
**40.** 类字段优先在构造器中初始化而不是类字段声明中调用方法；类字段初始化顺序依赖构造器参数时尤其如此。
**41.** 访问器（getter/setter）不应有副作用；需要副作用时用方法，不要伪装成属性。
**42.** `Symbol` 用于需要唯一键且不与字符串键冲突的场景；不要用它模拟私有字段。
**43.** 数组解构交换变量用 `[a, b] = [b, a]`；但热路径中多次交换应考虑显式临时变量，避免数组分配。
**44.** 布尔参数超过一个时用选项对象代替（`fn({ retry: true, cache: false })`），避免调用处出现 `fn(true, false)` 的不可读签名。
**45.** 数字 `0` / `-0` 在 `Object.is` 下不同；需要区分时用 `Object.is`，否则用 `===` 并接受 `-0 === 0`。
**46.** `Array.from()` 用于将可迭代对象或类数组转为数组；`Array.from({ length: n }, (_, i) => ...)` 是生成序列的惯用写法。
**47.** `String.prototype.trimStart()` / `trimEnd()` 优先于 `trim()` 当只应去掉一侧空白时；意图更精确。
**48.** `Object.entries()` / `Object.fromEntries()` 用于对象与条目数组之间的转换；不要手写 `for...in` 累积，后者会遍历原型链。
**49.** `for...in` 只用于遍历对象可枚举字符串键且确实需要原型链时；数组遍历永远不用 `for...in`。
**50.** 正则表达式的 `lastIndex` 在 `g` / `y` 标志下是有状态的；共享正则对象跨调用时每次重置或使用非全局版本，避免漏匹配。


### 块级（50 条）

**1.** 异步函数内 `await` 的顺序应反映真实依赖；无依赖的并行操作用 `Promise.all`，不要逐个 `await` 串行化。
**2.** 需要“全部结束、无论成败都拿到结果”时用 `Promise.allSettled`；`Promise.all` 在第一个拒绝时丢弃其余结果。
**3.** 需要“快速失败且取消其余”时，共享一个 `AbortController` 的 signal，让第一个失败触发兄弟操作取消。
**4.** 可取消的异步操作（fetch、定时器、流）应接受 `AbortSignal`，并在 `finally` 中清理监听器和定时器。
**5.** `try/catch/finally` 中，`finally` 不应包含 `await` 可能抛出的操作而不加保护；清理失败不应掩盖主错误。
**6.** 循环中 `await` 只应用于“下一次迭代依赖上一次结果”的场景；否则先收集 promise 再统一等待。
**7.** `for await...of` 用于异步可迭代对象；不要手动 `iterator.next()` 循环，除非需要细粒度控制。
**8.** 流（Stream）处理必须显式处理 `error` 事件或使用 `pipeline()` / `pipeline` from `node:stream/promises`；未处理的流错误会导致进程崩溃或资源泄漏。
**9.** `Buffer` 与字符串转换时显式指定编码（`buffer.toString('utf8')`）；依赖默认编码会在非 UTF-8 数据上静默出错。
**10.** 文件操作使用 `node:fs/promises` 的异步 API；`fs.readFileSync` 只用于启动阶段或 CLI 工具，不用于请求处理路径。
**11.** 路径拼接使用 `node:path` 的 `join` / `resolve`，不要手写 `'/'`；Windows 与 POSIX 的分隔符差异会在此暴露。
**12.** 环境变量读取集中在启动阶段并验证；请求处理中不要反复读 `process.env`，也不要假设 `string | undefined` 已经过检查。
**13.** 模块级可变状态（计数器、缓存、连接）在测试之间必须可重置；否则并行测试会互相污染。
**14.** CJS 中循环依赖会暴露“部分初始化的 `exports`”；打破循环的首选是把共享逻辑提取到第三个模块，次选是惰性 `require()` 或依赖注入。
**15.** ESM 中循环依赖使用实时绑定，但访问未初始化绑定时会抛 TDZ 错误；不要把“ESM 能处理循环”当作可以随意循环的理由。
**16.** 动态 `require()` 在 ESM 中不可用；需要同步加载 CJS 模块时用 `createRequire(import.meta.url)`。
**17.** ESM 中 `__dirname` / `__filename` 不存在；用 `import.meta.dirname` / `import.meta.filename`（Node 20.11+）或 `fileURLToPath`。
**18.** 顶层 `await` 在 ESM 中可用，但会推迟依赖该模块的所有模块的执行；库的入口模块不要用顶层 `await` 做可选初始化。
**19.** `JSON.parse` 的结果是 `any`；在边界处立即用运行时校验（Zod、Valibot、手写守卫）收窄，不要直接流入业务逻辑。
**20.** 对象展开 `{ ...a, ...b }` 是浅合并；嵌套对象需要显式逐层处理，不要假设展开是深合并。
**21.** 数组的 `sort()` 默认按字符串字典序；数字排序必须传比较函数 `(a, b) => a - b`。
**22.** `map` / `filter` / `reduce` 链中，每一步的中间数组都是真实分配；在确认是热路径后，再考虑合并为单次 `reduce` 或循环。
**23.** `reduce` 的初始值应显式提供，除非空数组行为已由类型和逻辑共同保证；没有初始值的 `reduce` 在空数组上抛错。
**24.** `Array.prototype.find` 返回 `T | undefined`；`noUncheckedIndexedAccess` 下索引访问同样返回 `T | undefined`，不要用非空断言绕过，先收窄。
**25.** 需要“找到并转换”时用 `flatMap` 或显式循环；`map().filter()` 产生中间数组且意图分离。
**26.** `Set` / `Map` 的迭代顺序是插入顺序；不要依赖 `Object.keys` 的顺序做逻辑，除非键都是非整数索引字符串。
**27.** 大对象的 `Object.keys()` / `Object.entries()` 在每个热路径调用中都会分配；需要频繁遍历时缓存键数组或改用 `Map`。
**28.** `switch` 中多个 `case` 共享同一逻辑时用 fallthrough 合并，但每个 fallthrough 点必须有注释；否则读者无法区分有意与遗漏。
**29.** 可辨识联合的分支处理中，`never` 穷尽检查放在 `default` 或末尾 `default: assertNever(x)`；不要用 `default: return` 静默吞掉新变体。
**30.** `satisfies` 用在“需要验证形状但保留窄化”的地方；需要类型标注时用 `:`，需要运行时校验时用校验库，三者不要互相替代。
**31.** `as` 类型断言只用于“比编译器知道更多”的边界（如 DOM 查询结果）；业务逻辑中的 `as` 应视为需要重构的信号。
**32.** 非空断言 `!` 只在“不变量已由外部条件保证且无法在类型层表达”时使用，并附注释说明保证来源。
**33.** `@ts-expect-error` 优于 `@ts-ignore`：前者在错误不再存在时会报错，后者会静默留下过期的抑制。
**34.** 泛型约束（`extends`）用于表达“输入必须具有某些形状”；不要把泛型当作“任何类型都能进来”的语法糖。
**35.** 函数重载优先用可辨识联合参数或泛型条件类型表达；重载签名是最后手段，因为它对实现签名的检查较弱。
**36.** 异步函数的返回类型显式写为 `Promise<T>`；不要依赖推断在公共 API 中“碰巧正确”。
**37.** `async` 函数中 `return await` 只在需要 `try/catch` 捕获被等待 promise 的拒绝时有意义；否则直接 `return` 避免额外微任务。
**38.** 事件监听器在对象生命周期结束时移除；长期存活的 emitter 上累积匿名监听器是内存泄漏的常见来源。
**39.** `EventEmitter` 的 `error` 事件必须有监听器；没有监听器的 `error` 事件会抛出并使进程崩溃。
**40.** 定时器（`setInterval` / `setTimeout`）的句柄应可清理；在服务关闭路径中 `clearInterval` / `clearTimeout` 并等待进行中的工作。
**41.** Worker 线程之间传递大对象时使用 `Transferable`（`ArrayBuffer` / `MessagePort`），避免结构化克隆的完整拷贝。
**42.** 子进程使用 `spawn` 而非 `exec` 处理不可信输入；`exec` 走 shell，注入风险不可控。
**43.** 文件流读写使用 `pipeline()` 连接，让错误和背压自动传播；手动 `pipe()` 不会在源头错误时销毁目标流。
**44.** `JSON.stringify` 遇到 `BigInt` 抛错，遇到 `undefined` / 函数在对象中静默省略、在数组中变为 `null`；边界序列化前确认值域。
**45.** 时间计算使用 `performance.now()` 做差值；`Date.now()` 受系统时钟调整影响，不适合测量耗时。
**46.** 加密货币、金额等精度敏感数值使用整数最小单位或 decimal 库；`number` 是 IEEE 754 双精度，不适合精确十进制运算。
**47.** `URL` 和 `URLSearchParams` 用于构造和解析 URL；字符串拼接会遗漏编码和保留字符处理。
**48.** 需要“在下一个事件循环迭代执行”时用 `setImmediate`（Node）或 `queueMicrotask`（微任务）；`setTimeout(fn, 0)` 的时序受计时器分辨率影响。
**49.** `AbortSignal.timeout(ms)` 用于简单超时；需要组合多个取消源时用 `AbortSignal.any([...])`，不要手动管理多个监听器。
**50.** 可辨识联合的状态转换中，每个分支返回新状态而不是原地修改共享对象；原地修改会让“当前状态”在并发或异步块中不可追踪。


### 方法级（50 条）

**1.** 导出函数的返回类型显式标注；公共 API 的返回类型是契约，不应由实现细节推断决定。
**2.** 参数使用 `readonly` 数组 / 对象类型（`readonly T[]`、`Readonly<T>`）当函数不修改输入时；调用者因此可以把可变值安全传入。
**3.** 接受“可能只读也可能可变”的数组时用 `readonly T[]`，返回新数组时用 `T[]`；不要用 `T[]` 接受只读数组，那会强迫调用者克隆。
**4.** 函数超过 3–4 个位置参数时改为选项对象；选项对象的字段用类型而不是注释说明。
**5.** 布尔返回值的方法以 `is` / `has` / `can` 开头，让调用处读起来是断言句。
**6.** 异步方法接受 `AbortSignal` 作为最后一个可选参数，并在操作开始时检查 `signal.aborted`。
**7.** 可辨识联合的构造函数返回具体变体类型，而不是宽泛的联合类型；让调用者保留窄化信息。
**8.** 泛型函数只在“输入类型与输出类型有关系”时使用泛型；无关的多态用联合类型或重载。
**9.** `satisfies` 用在“验证对象形状但保留字面量窄化”的方法返回值上；需要契约类型时用标注，需要运行时验证时用校验库。
**10.** 方法签名中的可选属性 `x?: T` 与 `x: T | undefined` 语义不同：前者表示可以缺席，后者表示必须存在但值可能为 `undefined`；`exactOptionalPropertyTypes: true` 强制区分。
**11.** 返回 `Promise<void>` 而不是 `void` 用于异步副作用方法；`void` 会让调用者误以为可以同步完成。
**12.** 抛出错误的方法在 JSDoc 中用 `@throws` 列出错误类型；调用者需要知道需要捕获什么。
**13.** `this` 依赖调用方式的方法应避免作为回调传递；需要传递时用箭头函数绑定或 `bind`，并在签名中让 `this` 类型显式。
**14.** 类方法不需要 `this` 时改为静态方法或模块级函数；无状态的 `this` 是隐式全局。
**15.** 接受回调的函数应约定回调的错误优先（Node 风格）或返回 promise（现代风格），不要在同一 API 中混用两种风格。
**16.** 工厂函数返回 `interface` / 类型别名而不是具体类；调用者不应依赖构造器细节。
**17.** `asserts` 断言函数用于需要“验证并收窄”的边界；内部用 `assert` 或抛出 `TypeError`，不要返回布尔值让调用者手动收窄。
**18.** 方法内部对 `any` 的使用必须立即收窄为具体类型；`any` 不应跨越函数边界传播。
**19.** 用 `unknown` 接受“任意值”的输入，然后在函数入口收窄；`any` 会关闭所有下游检查。
**20.** 方法返回的集合如果是内部状态的视图，返回 `ReadonlyArray` / `ReadonlyMap`；返回副本时明确文档说明“这是快照”。
**21.** 缓存方法的结果时，缓存键必须包含所有影响结果的输入；遗漏参数是“缓存返回错误值”的经典原因。
**22.** `async` 方法内部的 `try/catch` 只捕获确实需要处理的错误；不需要本地处理时让错误向上传播，不要在每一层都 `catch` 后重新抛出。
**23.** 错误包装使用 `new Error(message, { cause: originalError })` 保留根因链；不要丢失 `cause` 再重新构造字符串。
**24.** 方法的副作用（I/O、日志、全局状态修改）应在命名或文档中可见；纯计算与有副作用的函数不要用同样的命名风格。
**25.** 重试方法接受 `maxRetries`、`signal` 和可选的 `onRetry` 回调；重试不应无限循环，且应尊重取消。
**26.** 超时方法使用 `AbortSignal.timeout()` 并将 signal 向下传递；在上层用 `Promise.race` 竞速超时会在底层继续运行泄漏的工作。
**27.** 序列化方法（`toJSON`、`encode`）遇到不可序列化值时抛出明确错误；静默省略字段会让下游数据不完整。
**28.** 反序列化方法在边界处做运行时校验；`JSON.parse` 之后直接 `as T` 是类型谎言，数据不受信任。
**29.** 类实现接口时用 `implements` 显式声明；`satisfies` 不替代 `implements` 的契约检查。
**30.** 重写方法使用 `override` 关键字（`noImplicitOverride: true`）；缺少 `override` 时拼错方法名会静默新增方法而非报错。
**31.** 泛型默认类型参数（`<T = unknown>`）用于“调用者可以省略但省略时有安全默认”的场景；默认类型不应比约束更窄而制造意外。
**32.** 条件返回类型（`T extends X ? A : B`）在公共 API 中要谨慎：它们难以被消费者推理，且对 `T` 的变化非常敏感。
**33.** 方法签名中的 `readonly` 元组（`readonly [string, number]`）用于固定形状的参数；可变元组会向调用者泄露内部可变性。
**34.** 返回 `Iterable<T>` 而不是 `T[]` 当方法只被迭代一次且不希望强制分配；需要多次遍历或索引时返回数组。
**35.** 生成器方法（`function*`）适合惰性序列；不要在生成器中持有需要显式清理的资源而不在 `finally` 中释放。
**36.** 方法参数中的回调如果可能异步，返回类型应为 `Promise<void>` 或明确文档说明“不等待”；同步回调签名的异步误用是静默 bug 来源。
**37.** `this` 类型（多态 `this`）用于链式 API 中保持子类类型；返回 `this` 而不是 `BaseClass`。
**38.** 方法内部不修改传入的对象，除非签名明确表达 `mutate` 语义；不可变风格让调用者可以安全共享引用。
**39.** 导出类的方法如果会变化，考虑用接口 + 工厂函数隔离；类的公共方法面是 semver 敏感区域。
**40.** 方法名中的 `get` 前缀只在“可能失败或需要计算”时使用；简单属性访问直接用 getter 或字段。
**41.** `async` 方法的返回值如果同时可能是同步值，返回 `Promise<T>` 统一契约；不要返回 `T | Promise<T>` 强迫调用者分支。
**42.** 方法接受 `object` 类型只在“真的需要任意非原始值”时使用；更窄的 `Record<string, unknown>` 或具体接口让意图可见。
**43.** 类型谓词（`x is T`）用于自定义收窄；谓词内部必须真正检查所有 `T` 的必要属性，否则是类型系统漏洞。
**44.** 方法级 `// @ts-expect-error` 必须附原因；无原因的抑制等同于关闭该行的类型检查。
**45.** 需要“在运行时保留类型信息”时用判别字段（`kind` / `type`），不要依赖 `instanceof` 跨模块边界；双包危害下 `instanceof` 会失败。
**46.** 方法返回的错误联合类型（`Result<T, E>` 风格）用于调用者必须显式处理失败的模式；抛异常适合“调用者不应恢复”的错误。
**47.** 导出方法的参数默认值只在“省略与显式传 `undefined` 行为相同”时使用；否则用可选参数 + 内部判断。
**48.** `as const` 用于枚举替代方案时，配套的类型用 `typeof CONSTANTS[keyof typeof CONSTANTS]` 提取；不要手动重复字面量。
**49.** 方法内部对 `process.env` 的读取集中在配置层；业务方法接受配置值，不直接读环境变量。
**50.** 方法名与 `package.json` 的 `exports` 子路径对齐；公共 API 的命名应让消费者能从包名和子路径推断行为，而不是从源码路径。


### 设计模式级（50 条）

**1.** 可辨识联合（discriminated union）用于建模“有限状态或变体集合”；`kind` / `type` 字面量字段是窄化的锚点。
**2.** 可辨识联合的消费端用 `switch` + `never` 穷尽检查，不用 `default` 兜底；新增变体时编译器强制更新所有分支。
**3.** `assertNever(x: never): never` 辅助函数用于穷尽检查；不要在每个 `switch` 中重复写 `throw new Error`。
**4.** 品牌类型（branded type）用于区分底层类型相同的领域值（`UserId = string & { __brand: 'UserId' }`）；构造函数负责产生品牌。
**5.** `satisfies` 用于“配置对象需要验证形状但保留字面量推断”；类型标注会拓宽字面量，`satisfies` 不会。
**6.** 避免“字符串状态”：`status: 'active' | 'inactive' | 'banned'` 优于 `status: string`；非法状态在类型层不可表示。
**7.** `enum` 优先用 `as const` 对象 + 联合类型替代；`enum` 需要运行时生成代码，与 type stripping 不兼容。
**8.** 接口用于对象形状契约，类型别名用于联合、交叉、工具类型；两者不要因为风格偏好重复定义同一形状。
**9.** `interface` 可以声明合并，`type` 不能；公共 API 的扩展点用 `interface`，需要精确联合或条件类型时用 `type`。
**10.** 模块边界默认使用命名导出；`export default` 不是主要 API 面，双格式包中默认导出对 CJS 消费者尤其不友好。
**11.** 新包默认 ESM-only（`"type": "module"`）；`require(esm)` 在 Node 20.19+ / 22.12+ 已稳定，只有需要支持更老 Node 或明确遗留消费者时才构建 CJS。
**12.** 需要同时服务 `import` 和 `require` 消费者时，优先用 `module-sync` 条件让两者解析到同一 ESM 文件，消除双包危害。
**13.** `exports` 映射中 `types` 条件必须在每个分支中排第一；顺序错误时 TypeScript 静默找不到类型。
**14.** `exports` 映射中 `default` 必须最后；自定义条件排在 `import` / `require` 之前；顺序错误会静默服务错误的文件。
**15.** 一旦添加 `exports`，未导出的路径对外不可见；显式导出 `"./package.json": "./package.json"`，许多工具需要它。
**16.** `exports` 的增删和重构是 semver-major；消费者可能在某个环境中依赖了你未意识到的子路径。
**17.** 双格式包应避免有状态单例；双包危害下 `instanceof` 跨格式失败、副作用运行两次、单例不再是单例。
**18.** CJS 中的循环依赖通过“提取共享模块 → 惰性 `require()` → 依赖注入”的顺序解决；不要依赖模块加载顺序的微妙时序。
**19.** ESM 中的循环依赖使用实时绑定，但模块求值顺序仍然重要；顶层代码不应依赖循环中另一模块的初始化状态。
**20.** `.mjs` / `.cjs` 扩展名用于显式声明模块格式；`.js` 继承最近的 `package.json` 的 `"type"`，跨目录复制时容易意外改变格式。
**21.** `import type` 是 ESM 中导入类型的唯一正确方式；值导入类型会在运行时崩溃，type stripping 下尤其危险。
**22.** `erasableSyntaxOnly: true` 用于确保代码可被 Node 原生 type stripping 执行；`enum`、参数属性、`import =` 等非可擦除语法会被排除。
**23.** Node 原生 type stripping 不读取 `tsconfig.json`；`paths` 别名、`target` 降级、扩展名省略在运行时均不生效。
**24.** 原生 type stripping 要求显式扩展名（`import './file.ts'`）；这与 `nodenext` 的 Node 模块解析一致，但不同于 `bundler` 的允许省略。
**25.** Node 拒绝 strip `node_modules/` 下的 `.ts` 文件；依赖的 TypeScript 包必须预编译，不能指望运行时剥离。
**26.** 需要 type stripping 不支持的语法（`enum`、装饰器、`.tsx`）时，使用完整的 loader（`tsx`、`ts-node`）或预编译，不要在生产路径依赖实验性 transform。
**27.** 工厂函数返回接口或类型别名，隐藏具体实现；需要消费者 `instanceof` 时返回具名类并接受跨包 `instanceof` 的限制。
**28.** 策略模式在 TypeScript 中就是“可辨识联合 + 穷尽 `switch`”或“接口 + 依赖注入”；不需要为每种策略新建类层次。
**29.** 依赖注入优先构造函数参数或选项对象；模块级单例依赖让测试难以隔离，且掩盖了真实的依赖关系。
**30.** 需要“在运行时替换实现”时用 `Record<Key, Handler>` 或 `Map` 注册表；封闭集合用 `switch` 避免动态查找。
**31.** 类型层面的“让非法状态不可表示”：多个可选字段组合中只有部分合法时，拆成可辨识联合变体，而不是在方法中反复验证。
**32.** `Readonly<T>` / `readonly T[]` 用于表达“消费者不应修改”的意图；运行时不可变需要 `Object.freeze`，但类型层 `readonly` 已能防止大部分误用。
**33.** `Record<string, T>` 与 `Map<string, T>` 的选择：需要频繁增删或非字符串键时用 `Map`，静态配置和 JSON 形状用 `Record`。
**34.** `Partial<T>` / `Required<T>` / `Pick<T>` / `Omit<T>` 用于派生类型，但公共 API 中过度使用工具类型会让类型不可读；必要时用具名接口包装。
**35.** 模板字面量类型（`` `${Prefix}-${string}` ``）用于有结构约束的字符串；不要用它替代运行时校验，它只在类型层可见。
**36.** 条件类型和 `infer` 用于类型层面的模式匹配；公共 API 中应封装为具名工具类型，避免消费者直接面对复杂条件表达式。
**37.** 映射类型（`{ [K in keyof T]: ... }`）用于批量转换；注意它们默认保留 `readonly` 和可选修饰符，需要时用 `-readonly` / `-?` 显式移除。
**38.** `Awaited<T>` 用于提取 promise 的解析类型；手写 `T extends Promise<infer U> ? U : T` 在公共 API 中应优先用标准工具类型。
**39.** 生成器 / 迭代器用于惰性序列和自定义遍历协议；不要在 `for...of` 消费者中假设可重复遍历，迭代器是一次性的。
**40.** 事件发射器作为观察者模式时，事件名用字符串字面量联合约束；`emitter.on('typo', ...)` 在类型层面不应通过。
**41.** CJS 中 `module.exports = { ...require('...') }` 的重导出模式是安全的，但会 eager 加载全部被重导出的模块；需要惰性时用 getter 或显式函数。
**42.** ESM 的 `export * from` 不重导出 default；需要重导出 default 时显式 `export { default } from '...'`。
**43.** 模块路径使用 Node subpath imports（`#internal/...`）替代 `tsconfig` 的 `paths` 别名，尤其在库中；`paths` 不会被 `tsc` 重写，消费者会看到不可解析的别名。
**44.** 密封类在 TypeScript 中通过 `private constructor` + 静态工厂模拟；但可辨识联合通常比密封类层次更符合习惯。
**45.** 装饰器只用于横切关注点（日志、指标、验证），且需要确认目标运行时支持；Node 原生 type stripping 不转换装饰器。
**46.** 异步资源（数据库连接、文件句柄、锁）用 `Symbol.asyncDispose` 或显式的 `close()` / `dispose()`；不要依赖 `FinalizationRegistry` 做及时清理。
**47.** 策略 / 插件集合在编译期已知时用联合类型 + `switch`；运行时动态注册用接口 + 注册表，并接受 `dyn` 分发的间接成本。
**48.** 错误类型层次用可辨识联合表达（`{ kind: 'network', ... } | { kind: 'validation', ... }`），不要用 `instanceof` 层次；跨包双格式下 `instanceof` 不可靠。
**49.** `Promise.withResolvers()` 用于需要从外部控制 promise 解析的场景；不要用它替代正常的 async/await 控制流。
**50.** 设计模式的选择标准是“让类型系统承担检查”；任何需要大量运行时断言和 `as` 维持的模式，应优先考虑可辨识联合或品牌类型。


### 项目级（50 条）

**1.** `package.json` 设置 `"type": "module"` 作为默认；需要 CJS 的文件用 `.cjs` 扩展名显式声明。
**2.** `package.json` 的 `engines.node` 声明支持的 Node 版本范围；CI matrix 从 `engines` 派生而不是硬编码。
**3.** 库的 `exports` 映射包含 `types` 条件且排第一；ESM-only 包只需 `types` + `default`，双格式包需要 `module-sync` 或 `import` / `require` 分支。
**4.** `files` 字段显式列出发布内容（通常是 `["dist"]`）；不要依赖 `.npmignore` 的隐式排除，它容易遗漏新增的敏感目录。
**5.** `package.json` 的 `main` / `module` 字段在 `exports` 存在时不再是解析入口，但部分旧工具仍读取；保留它们指向兼容文件，不要让它们与 `exports` 矛盾。
**6.** `publishConfig.provenance: true` 用于 npm 发布来源证明；要求公共仓库和 CI 中的 OIDC 身份。
**7.** 使用 pnpm workspaces 管理 monorepo：`pnpm-workspace.yaml` 声明成员，本地包用 `workspace:` 协议引用。
**8.** 根 `package.json` 的 `packageManager` 字段固定 pnpm 版本；Corepack 据此自动切换，避免“在我机器上能装”的依赖解析差异。
**9.** pnpm 的严格 `node_modules` 布局阻止幽灵依赖；如果代码能解析未声明的包，说明有依赖被意外提升，应修复而不是关闭 strict。
**10.** workspace 共享配置（TypeScript、ESLint、Prettier/Biome）放在根目录的独立包或配置文件中，成员继承而不是复制。
**11.** 单元测试与实现就近放置（`*.test.ts` 同目录）或 `tests/`；集成测试与单元测试分开目录，避免 `node --test` 误把集成测试当单元测试运行。
**12.** 零依赖的纯库或简单服务优先 `node:test` + `node:assert`；它稳定、零配置、支持 mock 和 TypeScript（通过 type stripping）。
**13.** 需要覆盖率阈值、稳定 watch 模式或复杂 mock 时用 Vitest；`node:test` 的覆盖率和 watch 截至 Node 26 仍为实验性，输出格式和标志可能变化。
**14.** Jest 只在已有 Jest 投资或框架强制要求（如某些 NestJS 配置）时保留；新 ESM/Vite 项目没有理由从 Jest 起步。
**15.** 测试中的异步断言使用 `await expect(...).rejects` 或 `assert.rejects`；浮动的 promise 在测试中会静默通过。
**16.** 时间相关测试使用假定时器（Vitest `vi.useFakeTimers`、`node:test` mock timers）而不是 `setTimeout` 等待真实时间。
**17.** 文件系统 / 网络 / 进程交互的测试使用临时目录和可控的本地 stub；不要依赖外部服务的可用性或固定端口。
**18.** 快照测试用于稳定的序列化输出和 CLI 帮助文本；快照更新经过 review，不在 CI 中自动接受。
**19.** 每个 workspace 包独立声明 `types` / `exports` / `dependencies`；不要从根 `package.json` “借”依赖，那会让包在单独发布时缺失依赖。
**20.** 库的 `tsconfig.json` 用 `module: "nodenext"` / `moduleResolution: "nodenext"`；`bundler` 允许的无扩展名导入在 Node 中会 `ERR_MODULE_NOT_FOUND`，满足 `nodenext` 的代码在所有环境都能工作。
**21.** `strict: true` 是库的最低要求；发布的 `.d.ts` 在严格模式下也必须能编译，否则消费者启用 strict 时会报错。
**22.** `noUncheckedIndexedAccess: true` 用于捕获数组/记录索引可能为 `undefined` 的真实运行时 bug；它在算法密集代码中可能噪音较大，按项目权衡，但库默认开启。
**23.** `exactOptionalPropertyTypes: true` 区分“属性可缺席”与“属性存在但为 `undefined`”；API 设计中的微妙差异在开启后才可见。
**24.** `verbatimModuleSyntax: true` 强制 `import type`，保证类型导入在转译时被完全擦除；这是 type stripping 和 bundler 兼容的基础。
**25.** `isolatedDeclarations` 用于库的快速 `.d.ts` 生成（SWC/oxc 等工具）；开启后导出声明必须显式标注类型，不能依赖推断。
**26.** `declarationMap: true` 生成 `.d.ts.map`，让消费者的“跳转到定义”导航到源码；发布时始终附带。
**27.** `moduleDetection: "force"` 确保每个文件被视为模块，防止缺少 import/export 的文件被当作全局脚本处理。
**28.** `skipLibCheck: true` 是标准做法，跳过对 `node_modules` 中 `.d.ts` 的类型检查；它不影响你自己代码的严格性。
**29.** 库的 `tsconfig` 不设置 `paths` 别名；用 Node subpath imports（`#internal/...`）或相对路径，因为 `paths` 不会被重写到输出中。
**30.** `target` 不低于 `es2022`；当前支持的 Node LTS 和 Bun 都支持 ES2022，更低目标会丢失顶层 `await` 和 `cause` 链等能力。
**31.** 单包仓库不开启 `composite: true`；那是 project references / monorepo 的特性，会引入不必要的构建产物。
**32.** 模块组织按领域职责（`domain/`、`services/`、`adapters/`）而不是文件类型（`controllers/`、`models/`、`helpers/`）；`utils/` 应被具体领域名替代。
**33.** 库的入口 `index.ts` 只做重导出和顶层文档，不承载实现；实现放在子模块中，`exports` 映射把子路径暴露给需要的消费者。
**34.** 公共 API 的命名和子路径在第一个稳定版本后视为契约；重命名或移动子路径按 semver-major 处理。
**35.** `error` 类集中定义在领域模块中；不要在每个文件中临时构造 `new Error('...')` 字符串错误。
**36.** 特性（feature）应是可加的；通过可选 peer dependencies 或独立子路径提供，不要用运行时环境变量在同一个包中分支。
**37.** 开发依赖在根 `package.json` 或独立的 `tooling` 包中；运行时 `dependencies` 只包含代码实际 import 的包。
**38.** `peerDependencies` 用于插件 / 框架适配器对宿主版本的契约；同时提供 `peerDependenciesMeta.optional` 用于真正可选的集成。
**39.** 提交 lockfile（`pnpm-lock.yaml` / `package-lock.json`）；CI 用 `--frozen-lockfile` / `npm ci` 从 lockfile 安装，禁止在 CI 中执行 `npm install` 或 `pnpm install` 无 frozen 标志。
**40.** `overrides`（npm）/ `pnpm.overrides` 用于临时固定传递依赖的安全修复；每条 override 应有原因和移除条件，定期审计。
**41.** 使用 `npm audit --audit-level=high --omit=dev` 或 `pnpm audit --audit-level=high` 作为 CI 门禁；`npm audit` 只覆盖已披露 CVE，需配合其他供应链工具。
**42.** Dependabot / Renovate 用于自动依赖更新；安全更新可自动合并，版本升级按 minor/patch 分组，major 单独 PR 审查。
**43.** `package.json` 的 `repository` / `license` / `description` / `keywords` 是发布元数据，不是装饰；provenance 也要求 `repository` 与公共仓库匹配。
**44.** 包名遵循 npm 命名规范；scope 包使用 `@scope/name`，不要用与现有流行包过于相似的名字（slopsquatting 风险）。
**45.** `prepublishOnly` 脚本运行完整的测试和构建；不要把 `prepublishOnly` 当作唯一测试手段，CI 应独立验证。
**46.** 库的 `sideEffects: false` 只在你确认所有模块都没有导入时副作用时设置；错误声明会导致打包器丢弃必要的副作用。
**47.** 测试覆盖率作为参考指标，不追求行覆盖率；关注分支覆盖和错误路径，但不为了数字写无断言测试。
**48.** Node.js 原生 TypeScript 支持（type stripping）在 Node 24 / 26 已稳定，但只支持可擦除语法；库仍应发布编译后的 JS + `.d.ts`，不要把 `.ts` 作为唯一产物发布。
**49.** CLI 工具可以使用 Node 原生 type stripping 直接运行 `.ts` 源码；库和需要跨版本兼容的包应预编译。
**50.** 项目的 `CHANGELOG` 按“新增 / 变更 / 弃用 / 移除 / 修复 / 安全”分类；公共 API 的弃用先用 JSDoc `@deprecated` 标注至少一个 minor 版本再移除。


### 工程级（50 条）

**1.** CI 固定顺序：格式检查 → lint → `tsc --noEmit`（或构建）→ 测试 → 打包 / 发布 dry-run；任何一步失败即阻塞合并。
**2.** CI 使用 `--frozen-lockfile`（pnpm）或 `npm ci`；永远不在 CI 中执行会修改 lockfile 的安装命令。
**3.** Node 版本 matrix 从 `package.json` 的 `engines` 派生；至少覆盖最低支持版本和当前 LTS。
**4.** 缓存 `~/.npm` 或 pnpm store，key 包含 lockfile 哈希；`setup-node` 的 `cache: 'pnpm'` / `cache: 'npm'` 已做这件事，不需要手写 `actions/cache` 除非需要更细粒度控制。
**5.** `actions/setup-node` 指定 `node-version` 时用 matrix 变量，不要硬编码单个版本；需要复现时用 `.nvmrc` 或 `engines` 作为单一来源。
**6.** 格式与 lint 选一个主栈：新项目优先 Biome（lint + format + import sorting，一个二进制）；已有 ESLint 投资升级到 flat config + ESLint v10；超大型代码库可考虑 Oxlint 做批量 lint + Prettier 格式化。
**7.** ESLint v9 已于 2026-08-06 EOL；v10 只支持 flat config（`eslint.config.js` / `.mjs`），`.eslintrc.*` 被忽略。
**8.** typescript-eslint 的类型感知规则（`recommendedTypeChecked` / `strictTypeChecked`）需要 `parserOptions.projectService: true`；没有类型信息时 Promise 和异步相关规则不会工作。
**9.** 类型感知 lint 限定在 `**/*.ts` 文件；对 `.js` 文件启用类型检查规则会报“文件不在项目中”或产生无意义结果。
**10.** `@typescript-eslint/no-floating-promises` 设为 error；未处理的 promise 拒绝是 Node 中进程崩溃和静默失败的常见来源。
**11.** `@typescript-eslint/no-explicit-any` 设为 error，测试文件可通过 overrides 放宽；`any` 应作为需要显式豁免的债务，而不是默认类型。
**12.** 使用 `consistent-type-imports` 规则强制 `import type`，与 `verbatimModuleSyntax` 形成双重保障；工具和编辑器都能在保存时自动修复。
**13.** Prettier 与 ESLint 共存时，`eslint-config-prettier` 放在配置数组最后，关闭所有与格式化冲突的 ESLint 规则。
**14.** 不要在同一组文件上运行两个格式化工具；Biome 和 Prettier 的格式规则不同，交替运行会产生无意义的 diff 噪音。
**15.** `tsc --noEmit` 作为独立的类型检查步骤在 CI 中运行；即使使用 bundler 或 type stripping 执行代码，类型检查不能被跳过。
**16.** 构建产物（`dist/`）在 CI 中从干净状态生成；不要提交 `dist/` 到版本控制，除非该包明确以提交产物为发布方式。
**17.** `package.json` 的 `prepack` / `prepublishOnly` 在 CI 中至少运行一次，验证发布包能独立构建；`npm pack --dry-run` 检查打包内容。
**18.** 发布流程使用 npm provenance（`--provenance` 或 `publishConfig.provenance: true`）；它把发布包与 CI 中的源代码身份绑定。
**19.** 发布 job 使用独立的环境审批，不被 PR 的并发组取消；不可逆的发布操作需要人工确认或受保护环境。
**20.** 每个发布 tag 对应 `package.json` 中的版本号；不要在 tag 之后修改版本，导致 npm 与 git 不一致。
**21.** 使用 Changesets（monorepo）或 changeset 风格的变更日志管理版本；版本 bump 与 CHANGELOG 由变更集生成，减少手动错误。
**22.** `npm audit` / `pnpm audit` 在 CI 中按 `--audit-level=high` 失败；但它是“地板”不是“天花板”，配合 `osv-scanner` 或 Socket 做更广的供应链覆盖。
**23.** 依赖安装脚本（postinstall 等）视为不可信代码：npm 12 / pnpm 11 默认阻止依赖脚本，需要时显式允许特定包，而不是全局放开。
**24.** lockfile 变更在 PR 中单独可见；依赖升级与业务变更分开 review，便于审计供应链变化。
**25.** 定期检查重复依赖（`pnpm why <pkg>` / `npm ls <pkg>`）；同一包多个版本不总是错误，但应有意识地接受。
**26.** `cargo` 式的“依赖最小化”原则同样适用于 npm：新依赖的引入需要理由，不能仅因“代码更短”自动采纳。
**27.** 对 `engines.node` 的最低版本在 CI 中实际安装并运行测试；声明支持但未测试的版本等于没有支持。
**28.** 跨平台 CI 至少覆盖 Linux + 一个非 Linux 目标（Windows 或 macOS）；路径分隔符、`__dirname`、文件系统大小写敏感性等差异需要对应 runner 暴露。
**29.** Miri 的对应物是 `--experimental-test-coverage` 之外的运行时检查：`node --throw-deprecation`、`--pending-deprecation` 和 `NODE_OPTIONS=--unhandled-rejections=strict` 可在 CI 中提前暴露问题。
**30.** 使用 `npm pkg fix` / `publint` 校验 `package.json` 的 `exports` / `types` / `main` 一致性；`exports` 顺序错误和缺失 `types` 是发布后才发现的高频问题。
**31.** `publint` 或 `@arethetypeswrong/cli` 在发布前运行，检查 ESM/CJS 解析和类型声明在 `node16` / `bundler` 两种 resolution 下的行为。
**32.** 库的 CI 中增加一个“消费者冒烟测试”：在临时目录中用 `npm pack` 的 tarball 安装，分别以 ESM `import` 和 CJS `require` 导入并调用一个公共 API。
**33.** 性能基准用 `tinybench` 或 `vitest bench`，不在 CI 中对微小差异下结论；共享 runner 的噪声使微基准不可靠，应在固定环境中比较。
**34.** 内存 / CPU profiling 用 `node --cpu-prof` / `--heap-prof` 或 `clinic` 生成火焰图；不要凭感觉判断“哪里慢”。
**35.** 生产启动使用 `node --enable-source-maps` 配合 source map，让堆栈可读；发布产物保留 source map，不要剥离。
**36.** 容器镜像使用多阶段构建：构建阶段装 devDependencies 并编译，运行阶段只保留 `node_modules --prod` 和产物；避免把工具链带入生产镜像。
**37.** 生产镜像中的 `NODE_ENV=production` 影响部分库的行为；但不要依赖它做安全性保证，它只是一个约定。
**38.** 处理 `unhandledRejection` 和 `uncaughtException` 时，记录后退出；继续运行在未知状态下比崩溃更危险。
**39.** 优雅关闭（SIGTERM）路径：停止接受新请求 → 等待进行中请求完成（带超时）→ 关闭连接池 → 退出；不要在 `SIGTERM` 处理器中同步阻塞。
**40.** 配置通过环境变量或配置文件注入，不在代码中硬编码密钥；CI 中 secrets 不写入日志，发布 provenance 不包含 secrets。
**41.** `npm publish` 前运行 `npm pack --dry-run` 并审查文件列表；确保 `files` 没有遗漏 README / LICENSE，也没有包含 `.env` / 测试 fixture 中的敏感数据。
**42.** 许可证字段与仓库 LICENSE 一致；依赖的许可证通过 `license-checker` 或 `pnpm licenses` 审计，避免引入不兼容许可证。
**43.** 使用 `corepack enable` 在 CI 和开发环境中固定包管理器版本；`packageManager` 字段是单一来源。
**44.** 依赖的 `peerDependencies` 冲突在安装时失败，不要用 `--legacy-peer-deps` 绕过；冲突通常意味着版本范围需要调整，而不是忽略。
**45.** 定期运行 `pnpm outdated` / `npm outdated` 并规划升级；长期不升级会让安全补丁和语言特性都无法落地。
**46.** Node.js 大版本升级作为独立 PR，只改 `engines`、CI matrix 和必要的兼容代码；不要与业务变更混在一起，以便定位行为变化。
**47.** 新 Node 版本带来的弃用警告（`--throw-deprecation`）在 CI 中暴露并修复；不要等到移除后才被动应对。
**48.** 测试执行使用 `--test-concurrency` 或 Vitest 的 `maxConcurrency` 根据 CI 资源调整；资源密集型测试（文件系统、网络、大内存）串行或标记为独立 job。
**49.** 日志使用结构化格式（JSON 行）而不是 `console.log` 拼接；结构化日志可被聚合和查询，字符串日志只能人读。
**50.** 工程级原则：**先测量，再优化；先清晰，再微调**。任何“为了性能”牺牲可读性的变更，都应附带基准数据说明收益和适用条件；没有测量的优化只是把成本换了个地方。


---

## 第二部分 · 迁移与重构执行手册（ESM / TypeScript 严格化 / 工具链统一）

> 适用于：CJS → ESM 迁移、`strict` 严格化、lint/format 工具链更换、Node 大版本升级。每阶段独立验证、独立提交。

### 2.0 操作约束

1. **Todo 先行**：写代码前把阶段展开为可勾选列表，每项标注验收条件。
2. **命令设超时**：`tsc --noEmit` 可能较慢，大型项目设 300–600s；测试和 lint 设 180–300s。
3. **落笔前通读**：`package.json` 的 `type` / `exports` / `engines`、`tsconfig`、模块格式分布、现有 lint 配置。

### 2.1 阶段清单

**阶段 1 · 基线审计**
- [ ] 统计 `.js` / `.mjs` / `.cjs` / `.ts` / `.mts` / `.cts` 分布；确认每个 `package.json` 的 `"type"`。
- [ ] 列出所有 `require()` / `module.exports` / `import` / `export` 的模块格式；标记 CJS 与 ESM 的边界。
- [ ] 记录 `tsc --noEmit` 的当前错误数、lint 告警数、测试覆盖率基线。
- [ ] 列出所有 `@ts-ignore` / `any` / 非空断言的使用点，标注是否有注释说明。
- **验收**：格式分布表、边界清单、三份基线数字。

**阶段 2 · 测试防护网**
- [ ] 为核心路径补特征测试；CJS 模块的导出形状和 ESM 的命名导出分别锁定。
- [ ] 如果准备迁移模块格式，先增加一个“双格式消费者测试”：分别用 `require` 和 `import` 加载公共 API。
- **验收**：待迁移模块有行为锁定测试。

**阶段 3 · TypeScript 严格化**
- [ ] 先启用 `strict: true`，修复 `noImplicitAny` / `strictNullChecks` 等基础错误。
- [ ] 再启用 `noUncheckedIndexedAccess` 和 `exactOptionalPropertyTypes`；这两项可能产生较多错误，按目录逐步推进。
- [ ] 启用 `verbatimModuleSyntax`，用 `consistent-type-imports` 自动修复导入。
- [ ] 将 `@ts-ignore` 替换为 `@ts-expect-error` 并加原因；无法修复的用 `@ts-expect-error` 显式记录。
- **验收**：`tsc --noEmit` 零错误；无裸 `@ts-ignore`。

**阶段 4 · 模块格式迁移（CJS → ESM）**
- [ ] 确认最低 Node 版本 ≥ 20.19.0，`require(esm)` 可用；否则保留 CJS 构建或使用动态 `import()` 互操作。
- [ ] 设置 `"type": "module"`；将需要保持 CJS 的文件重命名为 `.cjs`。
- [ ] 将 `require()` 改为 `import`，`module.exports` 改为命名导出；`exports` 映射按 ESM-only 或 `module-sync` 更新。
- [ ] 替换 `__dirname` / `__filename` 为 `import.meta.dirname` / `import.meta.filename`。
- [ ] 处理循环依赖：优先提取共享模块，其次惰性 `require` / 动态 `import`。
- **验收**：所有公共入口在 ESM 和 CJS 消费者中都通过冒烟测试；无 `ERR_REQUIRE_ESM`。

**阶段 5 · 工具链统一**
- [ ] 选一个主栈（Biome 或 ESLint + Prettier 或 Oxlint + Prettier）；不在同一文件集上运行两个格式化工具。
- [ ] ESLint 从 eslintrc 迁移到 flat config（ESLint v10 不再支持 eslintrc）；typescript-eslint 启用 `recommendedTypeChecked`。
- [ ] 在 CI 中加入 `publint` 和消费者冒烟测试。
- **验收**：格式和 lint 通过；`exports` / `types` 在 `node16` 和 `bundler` resolution 下均可解析。

**阶段 6 · CI 与供应链加固**
- [ ] CI 改用 `--frozen-lockfile` / `npm ci`；加入 Node matrix、audit、provenance。
- [ ] 配置 Dependabot / Renovate 分组更新；lockfile 变更单独 review。
- [ ] 加入 `--throw-deprecation` 和 `--unhandled-rejections=strict` 用于提前暴露问题。
- **验收**：CI 全绿；audit 无 high 以上；发布 dry-run 通过。


---

## 第三部分 · ESM / CJS 互操作专章

### 3.1 格式决策

| 场景 | 建议 |
| :--- | :--- |
| 新包，最低 Node ≥ 20.19 | **ESM-only**（`"type": "module"`） |
| 需要同时服务 `import` 和 `require` | ESM 为主 + `module-sync` 条件，让两者解析到同一 ESM 文件 |
| 必须支持 Node < 20.19 或遗留 CJS 消费者 | 双格式构建：ESM + CJS，`exports` 按 `import` / `require` 分支 |
| 遗留 CJS 包，不迁移 | `.cjs` 显式声明，`exports` 用 `require` 分支，避免 `.js` + `"type": "module"` 的冲突 |

### 3.2 常见错误与修复

| 错误 | 原因 | 修复 |
| :--- | :--- | :--- |
| `ERR_REQUIRE_ESM` | CJS `require()` 了 ESM 包 | 升级到 Node ≥ 20.19，或用动态 `import()` |
| `ERR_MODULE_NOT_FOUND` | ESM 导入缺少扩展名，或 `nodenext` 下使用 `bundler` 风格省略 | 补全 `.js` / `.ts` 扩展名；库用 `nodenext` |
| `__dirname is not defined` | ESM 无 CJS 全局 | `import.meta.dirname` 或 `fileURLToPath(import.meta.url)` |
| 双包危害：`instanceof` 失败、单例重复 | 同一包同时以 CJS 和 ESM 加载 | ESM-only 或 `module-sync` 条件 |
| `exports` 中 `types` 找不到 | `types` 不在分支首位 | 把 `"types"` 放在每个条件块的第一项 |
| 原生 type stripping 报 `ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX` | 使用了 `enum`、参数属性、`import =` 等非可擦除语法 | 启用 `erasableSyntaxOnly: true`，改用 `as const` 对象或显式赋值 |


---

## 第四部分 · 工具链参考

### 4.1 lint / format 栈选择（2026 年中）

| 栈 | 选它当 | 代价 |
| :--- | :--- | :--- |
| **Biome**（lint + format + import sorting） | 新项目；想要一个工具、一个配置、快 CI；TS/JS/JSON/CSS | 类型感知规则基于 Biome 自身推断，覆盖窄于 typescript-eslint；插件生态较小 |
| **ESLint v10 + typescript-eslint + Prettier** | 已有 ESLint 投资；需要细分插件；需要最大类型感知规则覆盖 | 最慢；三个工具/配置需要对齐 |
| **Oxlint + Prettier** | 超大代码库，lint 速度是瓶颈；想要 ESLint 兼容规则在 Rust 速度下运行 | 仅 lint，格式化单独工具；JS 插件支持 alpha；Vue/Svelte/Angular 自定义解析器不完整 |

**决策捷径**：新 TS 库/服务 → Biome；已有 ESLint 且能工作 → 升级到 v10 flat config；Next.js → 用框架自带 lint 配置，不要手搓。

### 4.2 测试选择（2026）

| 场景 | 推荐 |
| :--- | :--- |
| 零依赖库、简单服务、纯 Node ESM | `node:test` + `node:assert`；mock 和 TS 通过 type stripping 可用 |
| Vite 项目、需要稳定 watch / 覆盖率阈值 / 复杂 mock | Vitest 5（要求 Node ^22.12 / ^24 / >=26） |
| 已有 Jest 投资或框架强制 | 保留 Jest，但新项目不从此起步 |
| 覆盖率 / watch 在 `node:test` 中 | 截至 Node 26 仍为实验性，生产依赖需谨慎 |

### 4.3 Node 原生 TypeScript 能力边界

- **稳定**：Node 24.12+ / 25.2+ 默认 type stripping，零类型检查、零 codegen，行号保持。
- **可运行**：内联类型注解、泛型、`as`、`interface`、`import type`、仅类型的 `namespace`。
- **报错**：`enum`、运行时 `namespace`、参数属性、`import =`、装饰器、`.tsx`。
- **不读取 `tsconfig`**：`paths`、`target` 降级、扩展名省略均不生效。
- **`node_modules` 下的 `.ts` 拒绝 strip**：依赖必须预编译。

### 4.4 CI 门禁顺序

`pnpm install --frozen-lockfile` → 格式检查 → `lint` → `tsc --noEmit` → `test`（含覆盖率）→ 构建 / 打包 → `publint` / `@arethetypeswrong/cli` → 消费者冒烟测试（ESM + CJS）→ `npm pack --dry-run` → 发布（provenance + 环境审批）。


---

## 附录 · AI / Agent 协作守则（2026 年基线）

1. **Todo 先行、逐项确认**：Agent 必须先输出带验收条件的任务分解；禁止跳过或合并迁移阶段。
2. **API 与工具版本核验**：AI 引用的 Node / TypeScript / 工具版本相关行为，以官方文档和 `CHANGELOG` 为准；例如 `node:test` 的覆盖率状态、`module-sync` 的最低 Node 版本、ESLint v9 的 EOL 日期，不应凭记忆断言。
3. **AI 产出的类型断言零信任**：LLM 为消除类型错误容易滥写 `as`、`any`、`@ts-expect-error`；这些必须人工审查并替换为收窄或校验。
4. **AI 产出的异步代码重点审查**：浮动的 promise、`forEach` 中的 async 回调、缺少 `AbortSignal` 的 fetch、未处理的 `error` 事件，是 AI 生成的 Node 代码的高频缺陷。
5. **依赖防幻觉（slopsquatting）**：AI 建议的每个包名核实其在 npm 的存在性、维护者、下载量和最近发布时间后再引入；新依赖走项目级 26 的准入理由。
6. **禁止批量重写**：AI 单次改动限定在一个模块 / 一个阶段内，保持可独立编译和回滚；diff 超出约定范围即拆分。
7. **AI 的 diff 按人类同等标准 review**：格式、lint、类型检查、测试、错误处理，一项不少。


## 结语

这份文档的层级结构与 Rust 版一致：**第一部分**是随查随用的检查清单；**第二部分**是迁移和重构的执行剧本；**第三部分**处理 ESM/CJS 这一 Node 特有的格式边界；**第四部分**是 2026 年工具链的事实参考。每次只改一个层面、保持测试通过、用证据修正判断——包括修正这份文档自己。
