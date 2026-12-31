mod navigation;
mod results;
mod setup;
mod update;
use crate::{
    Screen, Workspace,
    cli::{Data, Entry, Page},
};
use cloudiful_ui::{Tokens, field, kit, primary, secondary, space, tokens};
use rune::{Color, Cx, El, ScrollSpec, TextStyle, col, el, row, text};
use rune_kit::Kit;

struct View<'a> {
    s: &'a Workspace,
    k: Kit,
    t: Tokens,
    compact: bool,
    rail: bool,
}

pub fn workspace(s: &Workspace, cx: &mut Cx<Workspace>) -> El {
    let dark = cx.system_dark();
    let width = cx.window_width();
    let v = View {
        s,
        k: kit(dark),
        t: tokens(dark),
        compact: width < 780.,
        rail: width >= 960.,
    };
    if s.setup.screen != Screen::Tasks {
        return v.setup(width);
    }
    let mut base = col().grow(1.).min_w(0.).min_h(0.).shrink();
    if let Some(report) = &s.setup.report
        && report.overridden
    {
        base = base.child(
            v.label(&report.summary, 13., 500., v.t.ink)
                .wrap()
                .wrap_anywhere()
                .padding(space::SM)
                .fill(v.t.active),
        );
    }
    if let Some(banner) = v.update_banner() {
        base = base.child(banner);
    }
    let reading = v.compact && s.reading;
    let mut queue = col()
        .key("queue")
        .grow(1.)
        .min_h(0.)
        .shrink()
        .child(v.heading(reading).key("heading"));
    if !s.trees && !reading {
        queue = queue.child(v.filters().key("filters"));
    }
    if let Some(page) = &s.list {
        if page.stale || page.partial {
            queue = queue.child(v.warning(page.stale, page.partial).key("warning"));
        }
        if reading {
            queue = queue.child(v.detail());
        } else {
            queue = queue
                .child(v.rule().key("list-top"))
                .child(v.list(page))
                .child(v.rule().key("list-bottom"))
                .child(v.footer(page));
        }
    } else {
        queue = queue.child(v.pending());
    }
    if !v.compact && !s.trees {
        let w = ((width - if v.rail { 166. } else { 0. }) * 0.39).clamp(320., 420.);
        queue = row()
            .grow(1.)
            .min_h(0.)
            .shrink()
            .child(col().w(w).child(queue))
            .child(el().w(1.).fill(v.t.line))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .fill(if dark { v.t.bg } else { v.t.accent_ink })
                    .child(v.detail()),
            );
    }
    (if v.rail { row() } else { col() })
        .fill(v.t.bg)
        .w_full()
        .h_full()
        .child(v.navigation())
        .child(base.child(queue))
}

impl View<'_> {
    fn label(&self, value: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
        text(value.into())
            .font(TextStyle {
                size,
                weight,
                line_height: size * 1.55,
                ..self.k.ty.ui
            })
            .color(color)
    }
    fn rule(&self) -> El {
        el().h(1.).fill(self.t.line.alpha(0.6))
    }
    fn heading(&self, reading: bool) -> El {
        let mut bar = row()
            .items_center()
            .gap(space::SM)
            .px(space::LG)
            .py(if self.compact { 6. } else { space::MD });
        if reading {
            bar = bar.child(
                secondary("返回列表")
                    .key("back")
                    .on_press(|s: &mut Workspace| s.reading = false)
                    .build(&self.k),
            );
        } else {
            bar = bar.child(self.label(
                if self.s.trees { "工作树" } else { "任务" },
                19.,
                700.,
                self.t.ink,
            ));
            if let Some(page) = &self.s.list {
                let count = page
                    .total
                    .map(|n| format!("共 {n} 项"))
                    .unwrap_or_else(|| format!("本页 {} 项", page.entries.len()));
                let summary = if self.s.trees || self.s.query.is_empty() {
                    count
                } else {
                    format!("{count}   ·   搜索：{}", self.s.query)
                };
                bar = bar.child(
                    self.label(summary, 13., 500., self.t.muted)
                        .min_w(0.)
                        .shrink()
                        .truncate(),
                );
            }
        }
        bar.child(el().grow(1.)).child(
            secondary("刷新")
                .key("refresh")
                .disabled(self.s.job.is_some())
                .on_press(|s: &mut Workspace| s.browse(s.page))
                .build(&self.k),
        )
    }
    fn filters(&self) -> El {
        let bar = row()
            .items_center()
            .gap(space::SM)
            .child(
                field(&self.s.draft)
                    .key("search")
                    .placeholder("搜索任务")
                    .max_len(256)
                    .on_edit(|s: &mut Workspace| &mut s.draft)
                    .on_submit(|s: &mut Workspace, _| s.search())
                    .build(&self.k)
                    .grow(1.)
                    .min_w(0.)
                    .shrink(),
            )
            .child(
                primary("搜索")
                    .key("submit")
                    .on_press(Workspace::search)
                    .build(&self.k),
            );
        const STATES: [(&str, &str); 3] =
            [("open", "未关闭"), ("closed", "已关闭"), ("all", "全部")];
        let selected = STATES
            .iter()
            .position(|&(state, _)| state == self.s.filter)
            .unwrap_or(STATES.len());
        let control = cloudiful_ui::segmented_control(
            "task-state",
            "任务状态",
            &STATES.map(|(_, name)| name),
            selected,
        )
        .on_pick(|s: &mut Workspace, i, _| {
            let state = STATES[i].0;
            if s.filter != state {
                s.filter = state;
                s.browse(1);
            }
        })
        .build(&self.k);
        let controls = if self.compact {
            row().items_center().child(bar.grow(1.).min_w(0.).shrink())
        } else {
            col().child(bar)
        };
        col()
            .px(space::LG)
            .gap(space::MD)
            .child(controls.gap(space::MD).child(control))
            .child(el())
    }
    fn warning(&self, stale: bool, partial: bool) -> El {
        let message = match (stale, partial) {
            (true, true) => "缓存数据可能过期 · 内容不完整",
            (true, false) => "缓存数据可能过期",
            _ => "内容不完整",
        };
        row()
            .padding(8.)
            .fill(self.k.c.warning.bg)
            .child(self.label(message, 13., 600., self.k.c.warning.fg).wrap())
    }
    fn pending(&self) -> El {
        let pane = col().grow(1.).min_w(0.).padding(16.).gap(12.).center();
        if let Some(error) = self.s.error {
            pane.child(self.label(error, 14., 500., self.t.ink).wrap())
                .child(
                    secondary("重试")
                        .key("retry")
                        .on_press(|s: &mut Workspace| {
                            if let Some(n) = s.selected {
                                s.select(n);
                            } else {
                                s.browse(s.page);
                            }
                        })
                        .build(&self.k),
                )
        } else {
            pane.child(self.label("正在读取…", 14., 500., self.t.muted))
        }
    }
    fn footer(&self, page: &Page) -> El {
        let p = self.s.page;
        row()
            .key("footer")
            .padding(space::SM)
            .gap(space::LG)
            .items_center()
            .child(el().grow(1.))
            .child(
                secondary("上一页")
                    .key("prev")
                    .disabled(p == 1)
                    .on_press(|s: &mut Workspace| s.browse(s.page.saturating_sub(1).max(1)))
                    .build(&self.k),
            )
            .child(self.label(format!("第 {p} 页"), 13., 500., self.t.ink))
            .child(
                secondary("下一页")
                    .key("next")
                    .disabled(!page.more)
                    .on_press(|s: &mut Workspace| s.browse(s.page.saturating_add(1)))
                    .build(&self.k),
            )
            .child(el().grow(1.))
    }
}
