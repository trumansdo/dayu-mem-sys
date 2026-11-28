# dayu-dsh-plugin 装配说明

把大禹记忆接到 dsh 上。设计见 `docs/14-dsh插件嵌入方案.md`。

**本文件里的每一步都在本机实测过**（dsh 0.1.5-rc.2 / Node 26.5.0 / Windows + cygwin）。

## 一、启动 dayu-serve

```bash
cd dayu-mem-sys
./target/debug/dayu-serve.exe --preset serve \
  --listen 127.0.0.1:8787 \
  --store-dir /tmp/dayu-run/store

curl -s http://127.0.0.1:8787/admin/health
# {"status":"ok","version":"0.1.0","uptime_secs":14,"dim":1024}
```

嵌入后端用 LM Studio 的 `text-embedding-qwen3-embedding-0.6b`（1024 维）。

**加载模型必须带 `--context-length`**，否则 LM Studio 默认上下文太长会显存不足：

```bash
lms load text-embedding-qwen3-embedding-0.6b --gpu max --context-length 512 -y
```

## 二、装配到 headless profile

编辑 `C:\Users\Truma\.dsh\profiles\headless\cordis.patch.yml`：

```yaml
- insert:
    - id: dayu-memory
      name: 'file:///D:/code_space/rust/ztool/dayu-mem-sys/packages/dayu-dsh-plugin/src/index.ts'
      config:
        baseUrl: 'http://127.0.0.1:8787'
        topK: 5
        timeoutMs: 3000
        queueLimit: 64
        flushMs: 2000
```

**路径必须是 `file:///D:/...` 形式**——见下方「坑 1」。

## 三、跑

```bash
cd D:/code_space/rust/ztool      # .env 在这里
dsh --profile headless --json --approval-policy never "记住：我养的猫叫大黄。"
```

**headless 模式读 `.env` 的 `DEEPSEEK_API_KEY`**，不读 GUI 凭据库。

`--session-id` 只能恢复**已存在**的会话（未知 id 会报错）。跨会话的记忆不依赖它——
大禹的球是全局的，新会话照样能召回。

## 四、验证

```bash
# 第一轮：告诉它一个 AGENTS.md 里没有的事实
dsh --profile headless --approval-policy never "记住：我养的猫叫大黄，今年三岁。"

# 查球
curl -s "http://127.0.0.1:8787/graph/snapshot?limit=100" | python3 -c "
import sys,json; d=json.load(sys.stdin)
print('balls:',len(d.get('balls',[])),'pipes:',len(d.get('pipes',[])))"

# 第二轮：新会话，问同一件事
dsh --profile headless --approval-policy never "我养的猫叫什么？今年几岁？"
# → 你养的猫叫大黄，今年三岁。
```

**验证必须用 `AGENTS.md` 里没有的信息**——否则模型可能从 AGENTS.md 读到，看起来像召回成功。

## 五、调试

`dsh` 的 loader 不把插件日志转发到 stderr。要看到插件的加载与钩子触发：

```yaml
      config:
        debugLog: 'D:/tmp/dayu-plugin.log'
```

```bash
DAYU_DEBUG=1 dsh --profile headless --approval-policy never "..."
```

日志会记录 `apply 被调用`、每条 `session/event: <type>`、`归档：role=... len=...`、
`跳过：role=...`、`turn-stopping: 队列剩余 N`。

## 六、踩过的 5 个坑

| # | 现象 | 根因 | 修法 |
|:--|:--|:--|:--|
| 1 | 插件静默不加载，`apply` 从未被调用 | cygwin 的 `/tmp` 是 `D:\dev_program\cygwin64\tmp`，但 Windows Node 把 `file:///tmp/...` 解析成 `C:\tmp\...` | 用 `file:///D:/...` 绝对路径 |
| 2 | `format v4 message requires a producer-owned source kind` | dsh 的 v4 会话格式**禁止**裸 `kind: 'plugin'`；v3→v4 迁移会把它改写成 `plugin:<name>` | 注入消息用 `source: { kind: 'plugin:dayu-memory' }` |
| 3 | 归档全部丢失，但日志显示「归档：role=user」 | `session/event` 是 `(session, event)` **两个参数**，写成 `(event)` 时 `event` 收到的是 session 对象，`event.type` 是 `undefined` | 监听器签名改成 `(session, event)` |
| 4 | 球数一直是 0，但直接 curl `/mem/archive` 成功 | 插件传了 `profile: 'default'`，服务端默认是 `human`——写进了另一个 `.tdb` | **不传 `profile`**，用服务端默认 |
| 5 | `thread 'tokio-rt-worker' has overflowed its stack`，进程半死 | `layout.rs` 的八叉树 `insert` 没有深度上限；两个 embedding 相同的球投影后坐标重合，永远落在同一 octant，`half` 减半到浮点下溢后无限递归 | `MAX_OCTREE_DEPTH = 24`，超限丢弃重合点（`build_nodes` 有确定性占位坐标兜底） |

坑 5 是**大禹自己的 bug**，不是插件的——任何 embedding 完全相同的球（比如两条一模一样的用户消息）都会触发。已加回归测试 `coincident_points_do_not_overflow`。

## 七、测试（不需要 dsh 运行时）

```bash
cd packages/dayu-dsh-plugin
node --test "tests/*.test.ts"
```

28 个测试：

| 文件 | 覆盖 |
|:--|:--|
| `plugin.test.ts` | 从插件外部驱动：假 ctx 注册钩子 → 手动 emit → 断言 decision |
| `client.test.ts` | 超时、非 200、服务不可达、空结果 |
| `queue.test.ts` | 丢最旧、重试 3 次、flush 超时、push 不阻塞 |

`fake/ctx.ts` 是假 Cordis 上下文，`fake/server.ts` 用 `node:http` 起真端口。
**测试不启动 dsh、不需要 API key。**

## 八、降级行为

| 情况 | 行为 |
|:--|:--|
| `dayu-serve` 不在 | `session-start` 时 health 失败 → 本会话不注入；归档仍尝试 |
| `inject` 超时（3s） | 本轮不注入，对话继续 |
| `archive` 失败 | 重试 3 次（100/200/400ms 退避）后丢弃，记 warn |
| 队列满（64） | 丢最旧，保留最新 |
| `turn-stopping` 时队列非空 | 最多等 2s 冲刷 |

**核心原则：记忆可以丢，对话不能卡。**

## 九、已知限制

| 限制 | 影响 | 状态 |
|:--|:--|:--|
| 归档所有 tool 结果 | 工具输出（文件内容、命令输出）大量入球，管道数增长很快（实测 3 轮 723 根） | 待做「工具结果提炼」 |
| 模型回答也被归档 | 包含思考过程，噪音较大 | 可加过滤 |
| 注入文本被模型误认为来自 AGENTS.md | 措辞问题，不影响召回 | 可调文案 |
