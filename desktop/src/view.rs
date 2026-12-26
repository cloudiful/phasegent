mod setup;
use crate::{
    Screen, Workspace,
    cli::{Data, Entry, Page},
};
use cloudiful_ui::{Tokens, field, kit, primary, secondary, tokens};
use rune::{Color, Cx, El, ScrollSpec, TextStyle, col, el, row, text};
use rune_kit::Kit;

struct View<'a> {
    s: &'a Workspace,
    k: Kit,
    t: Tokens,
    compact: bool,
}

pub fn workspace(s: &Workspace, cx: &mut Cx<Workspace>) -> El {
    let dark = cx.system_dark();
    let v = View {
        s,
        k: kit(dark),
        t: tokens(dark),
        compact: cx.window_width() < 780.,
    };
    if s.setup.screen != Screen::Tasks {
        return v.setup(cx.window_width());
    }
    let mut base = col().fill(v.t.bg).w_full().h_full().child(v.header());
    if let Some(report) = &s.setup.report
        && report.overridden
    {
        base = base.child(
            v.label(&report.summary, 13., 500., v.t.ink)
                .wrap()
                .wrap_anywhere()
                .padding(8.),
        );
    }
    if !s.trees {
        base = base.child(v.filters().key("filters"));
    }
    if let Some(page) = &s.list {
        if page.stale || page.partial {
            base = base.child(v.warning(page.stale, page.partial).key("warning"));
        }
        let mut body = row().key("results").grow(1.).min_h(0.).shrink();
        let list = v.list(page);
        if s.trees {
            body = body.child(list.w_full());
        } else {
            body = body
                .child(list.w((cx.window_width() * 0.39).clamp(238., 420.)))
                .child(el().w(1.).fill(v.t.line))
                .child(v.detail());
        }
        base = base.child(body).child(v.footer(page).key("footer"));
    } else {
        base = base.child(v.pending().key("pending"));
    }
    base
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

    fn header(&self) -> El {
        let mut bar = row()
            .items_center()
            .padding(14.)
            .gap(10.)
            .fill(self.t.side)
            .child(self.label("Phasegent", 18., 700., self.t.ink))
            .child(
                self.label(&self.s.directory, 13., 400., self.t.muted)
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .truncate(),
            );
        for (trees, name) in [(false, "任务"), (true, "工作树")] {
            let active = self.s.trees == trees;
            bar = bar.child(
                (if active {
                    primary(name)
                } else {
                    secondary(name)
                })
                .key(name)
                .on_press(move |s: &mut Workspace| {
                    if s.trees != trees {
                        s.trees = trees;
                        s.browse(1);
                    }
                })
                .build(&self.k),
            );
        }
        for (name, screen) in [("任务平台", Screen::Platform), ("开发工具", Screen::Tools)]
        {
            bar = bar.child(
                secondary(name)
                    .key(name)
                    .on_press(move |s: &mut Workspace| s.navigate(screen))
                    .build(&self.k),
            );
        }
        bar.child(
            secondary("刷新")
                .key("refresh")
                .disabled(self.s.job.is_some())
                .on_press(|s: &mut Workspace| s.browse(s.page))
                .build(&self.k),
        )
    }

    fn filters(&self) -> El {
        let bar = row()
            .padding(12.)
            .items_center()
            .gap(8.)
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
        bar.child(
            cloudiful_ui::segmented_control(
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
            .build(&self.k),
        )
    }

    fn warning(&self, stale: bool, partial: bool) -> El {
        let message = match (stale, partial) {
            (true, true) => "缓存数据可能过期 · 内容不完整",
            (true, false) => "缓存数据可能过期",
            _ => "内容不完整",
        };
        row()
            .padding(8.)
            .fill(self.t.active)
            .child(self.label(message, 13., 600., self.t.ink).wrap())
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

    fn list(&self, page: &Page) -> El {
        let mut list = col()
            .key(format!("list-{}-{}", self.s.trees, self.s.page))
            .padding(8.)
            .gap(4.)
            .fill(self.t.side)
            .scroll(ScrollSpec::default());
        if page.entries.is_empty() {
            let message = if self.s.trees {
                "本页没有工作树"
            } else {
                "本页没有匹配的任务"
            };
            return list.child(
                self.label(message, 14., 500., self.t.muted)
                    .wrap()
                    .padding(12.),
            );
        }
        for entry in &page.entries {
            let card = col()
                .gap(4.)
                .padding(12.)
                .radius(self.t.radius)
                .fill(self.t.bg);
            list = list.child(match entry {
                Entry::Tree { branch, path } => card
                    .child(
                        self.label(branch, 15., 600., self.t.ink)
                            .wrap()
                            .wrap_anywhere(),
                    )
                    .child(
                        self.label(path, 13., 400., self.t.muted)
                            .wrap()
                            .wrap_anywhere(),
                    ),
                Entry::Task(task) => {
                    let n = task.number;
                    let selected = Some(n) == self.s.selected;
                    let card = if selected {
                        card.fill(self.t.active)
                    } else {
                        card
                    };
                    card.key(format!("issue-{n}"))
                        .role("button")
                        .label(format!("#{n} {} {}", task.title, task.state))
                        .focusable(true)
                        .focus_ring(2., 0., self.t.accent)
                        .press_on_return()
                        .on_press(move |s: &mut Workspace| s.select(n))
                        .child(self.label(
                            format!("#{n}   ·   {}", task.state),
                            12.,
                            600.,
                            if selected {
                                self.t.accent
                            } else {
                                self.t.muted
                            },
                        ))
                        .child(
                            self.label(&task.title, 14., 500., self.t.ink)
                                .wrap()
                                .wrap_anywhere(),
                        )
                }
            });
        }
        list
    }

    fn detail(&self) -> El {
        if self.s.selected.is_none() {
            return el().grow(1.);
        }
        let Some(Data::Detail {
            task,
            body,
            project,
            stale,
            partial,
        }) = &self.s.detail
        else {
            return self.pending();
        };
        let mut pane = col()
            .key(format!("detail-{}", task.number))
            .grow(1.)
            .min_w(0.)
            .shrink()
            .padding(if self.compact { 16. } else { 28. })
            .gap(14.)
            .scroll(ScrollSpec::default());
        if *stale || *partial {
            pane = pane.child(self.warning(*stale, *partial));
        }
        pane.child(
            self.label(
                format!("#{}   ·   {}     {}", task.number, task.state, project),
                13.,
                600.,
                self.t.accent,
            )
            .wrap()
            .wrap_anywhere(),
        )
        .child(
            self.label(
                &task.title,
                if self.compact { 18. } else { 22. },
                650.,
                self.t.ink,
            )
            .wrap()
            .wrap_anywhere(),
        )
        .child(el().h(1.).fill(self.t.line))
        .child(
            self.label(
                if body.trim().is_empty() {
                    "暂无描述"
                } else {
                    body
                },
                15.,
                400.,
                self.t.ink,
            )
            .wrap()
            .wrap_anywhere(),
        )
    }

    fn footer(&self, page: &Page) -> El {
        let p = self.s.page;
        let count = page
            .total
            .map(|n| format!("共 {n} 项"))
            .unwrap_or_else(|| format!("本页 {} 项", page.entries.len()));
        let summary = if self.s.trees || self.s.query.is_empty() {
            count
        } else {
            format!("{count}   ·   搜索：{}", self.s.query)
        };
        row()
            .padding(12.)
            .gap(12.)
            .items_center()
            .child(
                self.label(summary, 13., 500., self.t.muted)
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .truncate(),
            )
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
    }
}
