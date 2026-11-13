//! 主界面
//!
//! S6 只做「能跑通」：拉数据、显示统计、显示轨迹列表。
//! Three.js 渲染在 S7 接入 `#stage`。

use leptos::prelude::*;

use crate::api;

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
                            "启动：dayu-serve --preset visual"
                        </div>
                    </div>
                }.into_any(),
                Load::Ready(s) => view! { <StagePlaceholder snapshot=s /> }.into_any(),
            }}
        </div>

        <aside id="panel">
            <div class="panel-header">
                <h1>"大禹记忆网络"</h1>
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

/// 画布占位：S7 会在这里挂 Three.js
#[component]
fn StagePlaceholder(snapshot: api::Snapshot) -> impl IntoView {
    let n = snapshot.balls.len();
    let p = snapshot.pipes.len();
    view! {
        <div style="display:flex;flex-direction:column;align-items:center;justify-content:center;height:100%;color:#7b8798;gap:8px">
            <div style="font-size:36px;color:#4fa8ff">{n.to_string()}</div>
            <div>"个球 / "</div>
            <div style="font-size:20px">{p.to_string()}</div>
            <div>"条管道"</div>
            <div style="margin-top:16px;font-size:12px">"Three.js 渲染将在 S7 接入"</div>
        </div>
    }
}
