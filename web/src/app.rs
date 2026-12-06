//! 主界面
//!
//! S6 只做「能跑通」：拉数据、显示统计、显示轨迹列表。
//! Three.js 渲染在 S7 接入 `#stage`。

use leptos::html;
use leptos::prelude::*;

use crate::api;
use crate::scene;

/// 页面状态
#[derive(Clone, Debug, PartialEq)]
enum Load {
    Loading,
    Ready(api::Snapshot),
    Failed(String),
}

#[component]
pub fn App() -> impl IntoView {
    let (state, set_state) = signal(Load::Loading);
    let (traces, set_traces) = signal(Vec::<api::ActivationTrace>::new());
    let (health, set_health) = signal(Option::<api::Health>::None);
    let (tick, set_tick) = signal(0u32);
    let (query, set_query) = signal(String::new());
    let (recall, set_recall) = signal(Option::<api::RecallResp>::None);
    let (recalling, set_recalling) = signal(false);
    let (detail, set_detail) = signal(Option::<api::BallDetail>::None);

    // 图上点球 → 拉详情；点空白 → 取消选中
    //
    // 这个闭包被 JS 长期持有（`scene::set_pick_callback`），调用时机完全由
    // 浏览器决定——可能落在 Leptos 的 reactive owner 之外。此时 `set()`
    // 会因为找不到 owner 而 panic（栈顶是 `Get::get`）。
    // `try_set` 在 owner 已失效时返回 Err 而不是 panic。
    let on_pick = Callback::new(move |id: String| {
        if id.is_empty() {
            // 空串 = 点到背景。场景侧自己会恢复聚焦，这里只需清面板。
            let _ = set_detail.try_set(None);
            return;
        }
        // 选中态交给场景：聚焦 + 呼吸光晕，Rust 不管视觉
        scene::select(Some(&id));
        leptos::task::spawn_local(async move {
            match api::ball_detail(&id).await {
                Ok(d) => {
                    let _ = set_detail.try_set(Some(d));
                }
                Err(e) => leptos::logging::error!("拉球详情失败：{e}"),
            }
        });
    });

    // 召回动作要同时被输入框回车和按钮点击复用。
    // 存进 `StoredValue` 而不是裸闭包：闭包捕获了多个 signal，裸闭包不满足 Copy，
    // 无法在多个 handler 里共享。
    let do_recall = StoredValue::new(move || {
        let q = query.get_untracked();
        if q.trim().is_empty() || recalling.get_untracked() {
            return;
        }
        set_recalling.set(true);
        leptos::task::spawn_local(async move {
            match api::recall(&q, 10).await {
                Ok(r) => {
                    // 高亮持久保留：用户需要对着结果看图上哪几颗球亮了
                    let ids: Vec<String> =
                        r.memories.iter().map(|m| m.memory_id.clone()).collect();
                    scene::highlight(&ids, 0.0);                    set_recall.set(Some(r));
                }
                Err(e) => leptos::logging::error!("召回失败：{e}"),
            }
            set_recalling.set(false);
        });
    });

    // SSE 订阅：流动与图变化都直接推过来，不用轮询
    Effect::new(move |_| {
        let set_state_sse = set_state;
        let set_traces_sse = set_traces;
        let set_tick_sse = set_tick;
        let es = api::subscribe_events(
            move |flow| {
                // 新流动：拉一次轨迹列表（含完整路径），比在事件里传全量便宜
                leptos::task::spawn_local(async move {
                    if let Ok(t) = api::recent_activations(20).await {
                        set_traces_sse.set(t);
                    }
                });
                let _ = flow;
            },
            move |changed| {
                // 图结构变了：重拉快照
                leptos::logging::log!("图变化：v{} ({})", changed.graph_version, changed.reason);
                let _ = set_state_sse;
                set_tick_sse.update(|t| *t += 1);
            },
        );
        // 组件卸载时关闭；这里页面是单例，泄漏一个连接不影响，
        // 但仍显式 drop 以便 trunk serve 热重载时不堆积。
        if let Ok(es) = es {
            let _ = &es;
        }
    });

    // 首次加载 + 每次 tick 刷新
    Effect::new(move |_| {
        let _ = tick.get();
        leptos::task::spawn_local(async move {
            match api::health().await {
                Ok(h) => set_health.set(Some(h)),
                Err(e) => {
                    set_state.set(Load::Failed(e.to_string()));
                    return;
                }
            }
            match api::snapshot("human", 5000).await {
                Ok(s) => set_state.set(Load::Ready(s)),
                Err(e) => set_state.set(Load::Failed(e.to_string())),
            }
            if let Ok(t) = api::recent_activations(20).await {
                set_traces.set(t);
            }
        });
    });

    view! {
        // 外层 flex 容器不能省：`mount_to_body` 把整个 App 挂在 body 下，
        // 而 body 是 block 布局。没有这层，`#stage` 的 `flex:1` 不生效，
        // canvas 的 `height:100%` 算出来是 0——页面全黑就是这个原因。
        <div id="app">
        <div id="stage">
            {move || match state.get() {
                Load::Loading => view! {
                    <div style="display:flex;align-items:center;justify-content:center;height:100%;color:#ffb454">
                        "正在加载图数据…"
                    </div>
                }.into_any(),
                Load::Failed(e) => view! {
                    <div style="display:flex;flex-direction:column;align-items:center;justify-content:center;height:100%;color:#f87171;gap:12px;padding:24px;text-align:center">
                        <div>"连接后端失败"</div>
                        <div style="color:#7b8798;font-size:12px">{e}</div>
                        <div style="color:#7b8798;font-size:12px">
                            "启动：dayu-mem-serve --preset visual"
                        </div>
                    </div>
                }.into_any(),
                Load::Ready(s) => view! { <Stage snapshot=s on_pick=on_pick /> }.into_any(),
            }}
        </div>

        <aside id="panel">
            <div class="panel-header">
                <h1>"大禹水利记忆网络"</h1>
                <span class="version">
                    {move || health.get().map(|h| h.version).unwrap_or_default()}
                </span>
            </div>
            <div class="panel-body">
                <Section title="连接状态">
                    {move || match (health.get(), state.get()) {
                        (Some(h), Load::Ready(_)) => view! {
                            <div class="kv">
                                <span class="k">"后端"</span>
                                <span class="v">
                                    <span class="status-dot ok"></span>
                                    {format!("在线 {}s", h.uptime_secs)}
                                </span>
                            </div>
                            <div class="kv">
                                <span class="k">"嵌入维度"</span>
                                <span class="v">{h.dim.to_string()}</span>
                            </div>
                        }.into_any(),
                        (_, Load::Failed(e)) => view! {
                            <div class="kv">
                                <span class="k">"后端"</span>
                                <span class="v" style="color:#f87171">
                                    <span class="status-dot err"></span>"离线"
                                </span>
                            </div>
                            <div class="empty">{e}</div>
                        }.into_any(),
                        _ => view! {
                            <div class="kv">
                                <span class="k">"后端"</span>
                                <span class="v" style="color:#ffb454">
                                    <span class="status-dot wait"></span>"连接中"
                                </span>
                            </div>
                        }.into_any(),
                    }}
                </Section>

                <Section title="图规模">
                    {move || match state.get() {
                        Load::Ready(s) => {
                            let a = s.aggregates.clone();
                            view! {
                                <div class="stat-big">{a.ball_total.to_string()}</div>
                                <div class="kv"><span class="k">"活跃球"</span><span class="v">{a.ball_active.to_string()}</span></div>
                                <div class="kv"><span class="k">"归档球"</span><span class="v">{a.ball_archived.to_string()}</span></div>
                                <div class="kv"><span class="k">"管道"</span><span class="v">{a.pipe_count.to_string()}</span></div>
                                <div class="kv"><span class="k">"布局耗时"</span><span class="v">{format!("{} ms", s.layout_ms)}</span></div>
                                <div class="kv"><span class="k">"图版本"</span><span class="v">{s.layout_version.to_string()}</span></div>
                                {if s.truncated {
                                    Some(view! { <div class="empty">"（已截断显示）"</div> })
                                } else {
                                    None
                                }}
                            }.into_any()
                        }
                        _ => view! { <div class="empty">"暂无数据"</div> }.into_any(),
                    }}
                </Section>

                <Section title="选中的球">
                    {move || match detail.get() {
                        None => view! {
                            <div class="empty">"点图上的球看详情"</div>
                        }.into_any(),
                        Some(d) => {
                            let head = format!(
                                "{} / 强度 {:.2} / 点亮 {} 次",
                                d.status, d.size_effective, d.lit_count
                            );
                            let body = if d.contents.len() > 1 {
                                d.contents.join(" ⏎ ")
                            } else {
                                d.content.clone()
                            };
                            let nums = format!(
                                "存储 {:.3} / 上限 {:.1} / 稳定度 {:.0}天",
                                d.size, d.size_ceiling, d.stability_days
                            );
                            let times = format!(
                                "建于 {} / 末次注水 {}",
                                &d.created_at[..10.min(d.created_at.len())],
                                &d.last_watered[..10.min(d.last_watered.len())],
                            );
                            let pipes = d.pipes.clone();
                            let pipe_count = pipes.len();
                            let shown: Vec<_> = pipes.into_iter().take(8).collect();
                            view! {
                                <div class="recall-head">{head}</div>
                                <div class="ball-content">{body}</div>
                                <div class="meta">{nums}</div>
                                <div class="meta">{times}</div>
                                {d.domain.clone().map(|dm| view! {
                                    <div class="meta">{format!("领域：{dm}")}</div>
                                })}
                                <div class="recall-head">
                                    {format!("关联 {pipe_count} 条（显示最强 {} 条）", shown.len())}
                                </div>
                                <For
                                    each=move || shown.clone()
                                    key=|p| p.peer.clone()
                                    children=move |p| {
                                        let peer = p.peer.clone();
                                        let label = format!("w {:.3}  {}", p.w, p.peer_preview);
                                        view! {
                                            <div
                                                class="memory-item compact"
                                                on:click=move |_| scene::highlight(&[peer.clone()], 0.0)
                                            >
                                                <div class="text">{label}</div>
                                            </div>
                                        }
                                    }
                                />
                            }.into_any()
                        }
                    }}
                </Section>

                <Section title="召回测试">
                    <div class="recall-form">
                        <input
                            class="input"
                            type="text"
                            placeholder="问一句，看能想起什么…"
                            prop:value=move || query.get()
                            on:input=move |ev| set_query.set(event_target_value(&ev))
                            on:keydown=move |ev| {
                                if ev.key() == "Enter" {
                                    do_recall.with_value(|f| f());
                                }
                            }
                        />
                        <button
                            class="btn primary"
                            disabled=move || recalling.get()
                            on:click=move |_| do_recall.with_value(|f| f())
                        >
                            {move || if recalling.get() { "召回中…" } else { "召回" }}
                        </button>
                    </div>

                    {move || match recall.get() {
                        None => view! { <div class="empty">"还没问过"</div> }.into_any(),
                        Some(r) if r.memories.is_empty() => view! {
                            <div class="empty">
                                {format!("没有想起任何东西（{} ms）", r.elapsed_ms)}
                            </div>
                        }.into_any(),
                        Some(r) => {
                            let head = format!(
                                "{} 条 / {} ms / {}",
                                r.memories.len(),
                                r.elapsed_ms,
                                &r.request_id[..8.min(r.request_id.len())],
                            );
                            let items = r.memories.clone();
                            view! {
                                <div class="recall-head">{head}</div>
                                <For
                                    each=move || items.clone()
                                    key=|m| m.memory_id.clone()
                                    children=move |m| {
                                        let id = m.memory_id.clone();
                                        let text = m.content.clone();
                                        let meta = format!(
                                            "{} / {}跳 / sim {:.3} / 强度 {:.2}",
                                            m.recall.tier,
                                            m.recall.hop,
                                            m.recall.semantic_sim,
                                            m.ball.size_effective,
                                        );
                                        view! {
                                            <div
                                                class="memory-item"
                                                on:click=move |_| scene::highlight(&[id.clone()], 0.0)
                                            >
                                                <div class="text">{text}</div>
                                                <div class="meta">{meta}</div>
                                            </div>
                                        }
                                    }
                                />
                            }.into_any()
                        }
                    }}
                </Section>

                <Section title="最近流动">
                    <button class="btn" on:click=move |_| set_tick.update(|t| *t += 1)>
                        "刷新"
                    </button>
                    <div style="margin-top:10px">
                        {move || {
                            let t = traces.get();
                            if t.is_empty() {
                                view! { <div class="empty">"还没有召回记录"</div> }.into_any()
                            } else {
                                view! {
                                    <For
                                        each=move || traces.get()
                                        key=|x| x.request_id.clone()
                                        children=move |tr| {
                                            let q = tr.query.clone();
                                            let meta = format!(
                                                "{} 球 / 最深 {} 跳 / {} ms",
                                                tr.lit_balls.len(),
                                                tr.max_depth,
                                                tr.elapsed_ms,
                                            );
                                            view! {
                                                <div class="trace-item">
                                                    <div class="q">{q}</div>
                                                    <div class="meta">{meta}</div>
                                                </div>
                                            }
                                        }
                                    />
                                }.into_any()
                            }
                        }}
                    </div>
                </Section>
            </div>
        </aside>
        </div>
    }
}

#[component]
fn Section(title: &'static str, children: Children) -> impl IntoView {
    view! {
        <div class="section">
            <div class="section-title">{title}</div>
            {children()}
        </div>
    }
}

/// 3D 画布
///
/// 初始化放在 `Effect` 里而不是 `on_mount`：数据可能在画布挂载前就到了，
/// `Effect` 会在两者都就绪后重跑一次。
#[component]
fn Stage(snapshot: api::Snapshot, on_pick: Callback<String>) -> impl IntoView {
    let canvas_ref = NodeRef::<html::Canvas>::new();
    let initialized = StoredValue::new(false);

    // 首次拿到 canvas 时初始化场景
    Effect::new(move |_| {
        let Some(canvas) = canvas_ref.get() else {
            return;
        };
        if initialized.get_value() {
            return;
        }
        scene::init(&canvas);
        // 拾取回调跟着场景初始化一起注册，只注一次
        scene::set_pick_callback(move |id| on_pick.run(id));
        initialized.set_value(true);
    });

    // 数据变化时重建几何
    Effect::new(move |_| {
        let snap = snapshot.clone();
        // 等 canvas 就绪
        if canvas_ref.get().is_none() {
            return;
        }
        let balls: Vec<scene::BallIn> = snap
            .balls
            .iter()
            .map(|b| scene::BallIn {
                id: b.id.clone(),
                x: b.x,
                y: b.y,
                z: b.z,
                size: b.size,
                size_effective: b.size_effective,
                lit_count: b.lit_count,
                status: b.status.clone(),
            })
            .collect();
        let pipes: Vec<scene::PipeIn> = snap
            .pipes
            .iter()
            .map(|p| scene::PipeIn {
                a: p.a.clone(),
                b: p.b.clone(),
                w: p.w,
            })
            .collect();
        scene::set_graph_data(&balls, &pipes);
    });

    // 窗口尺寸变化时同步画布
    let on_resize = move |_| {
        if let Some(canvas) = canvas_ref.get() {
            scene::resize(&canvas);
        }
    };
    window_event_listener(leptos::ev::resize, on_resize);

    view! {
        <canvas node_ref=canvas_ref style="width:100%;height:100%;display:block"></canvas>
    }
}
