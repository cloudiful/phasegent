use super::*;
use cloudiful_ui::{BadgeTone, badge};
use rune::icon;

impl View<'_> {
    fn status(&self, state: &str) -> (BadgeTone, Color) {
        match state {
            "未关闭" => (BadgeTone::Success, self.k.c.success.fg),
            "已关闭" => (BadgeTone::Neutral, self.t.muted),
            _ => (BadgeTone::Info, self.k.c.info.fg),
        }
    }
    pub(super) fn list(&self, page: &Page) -> El {
        let mut list = col()
            .key(format!("list-{}-{}", self.s.trees, self.s.page))
            .grow(1.)
            .min_h(0.)
            .shrink()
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
                    .padding(space::LG),
            );
        }
        for entry in &page.entries {
            let item = match entry {
                Entry::Tree { branch, path } => row()
                    .px(space::XL)
                    .py(space::LG)
                    .gap(space::MD)
                    .child(
                        el().py(3.)
                            .child(icon(&navigation::BRANCH, 18.).color(self.t.accent)),
                    )
                    .child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .shrink()
                            .gap(space::XS)
                            .child(
                                self.label(branch, 16., 650., self.t.ink)
                                    .wrap()
                                    .wrap_anywhere(),
                            )
                            .child(
                                self.label(path, 14., 400., self.t.muted)
                                    .wrap()
                                    .wrap_anywhere(),
                            ),
                    ),
                Entry::Task(task) => {
                    let n = task.number;
                    let selected = Some(n) == self.s.selected;
                    let (_, color) = self.status(&task.state);
                    let item = row()
                        .key(format!("issue-{n}"))
                        .role("button")
                        .label(format!("#{n} {} {}", task.title, task.state))
                        .focusable(true)
                        .focus_ring(2., 0., self.t.accent)
                        .press_on_return()
                        .on_press(move |s: &mut Workspace| {
                            s.reading = true;
                            s.select(n);
                        });
                    let edge = el().w(3.);
                    let item = if selected {
                        item.fill(self.t.active).child(edge.fill(self.t.accent))
                    } else {
                        item.hover_fill(self.t.side).child(edge)
                    };
                    item.child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .shrink()
                            .gap(space::XS)
                            .padding(space::MD)
                            .child(
                                row()
                                    .items_center()
                                    .gap(space::SM)
                                    .child(el().w(7.).h(7.).radius(4.).fill(color))
                                    .child(
                                        self.label(&task.state, 12., 450., self.t.muted)
                                            .min_w(0.)
                                            .shrink()
                                            .wrap()
                                            .wrap_anywhere(),
                                    )
                                    .child(self.label(format!("#{n}"), 12., 450., self.t.muted)),
                            )
                            .child(
                                self.label(
                                    &task.title,
                                    15.,
                                    if selected { 600. } else { 500. },
                                    self.t.ink,
                                )
                                .wrap()
                                .wrap_anywhere(),
                            ),
                    )
                }
            };
            list = list.child(item).child(self.rule());
        }
        list
    }
    pub(super) fn detail(&self) -> El {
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
            .min_h(0.)
            .shrink()
            .padding(if self.compact { space::LG } else { 28. })
            .gap(space::LG)
            .scroll(ScrollSpec::default());
        if *stale || *partial {
            pane = pane.child(self.warning(*stale, *partial));
        }
        let (tone, color) = self.status(&task.state);
        let state = if task.state.chars().count() <= 10 {
            badge(&task.state, tone).build(&self.k)
        } else {
            self.label(&task.state, 13., 600., color)
                .min_w(0.)
                .shrink()
                .wrap()
                .wrap_anywhere()
        };
        pane = pane
            .child(
                row()
                    .gap(space::MD)
                    .items_center()
                    .child(
                        self.label(
                            format!("{project}  #{}", task.number),
                            14.,
                            500.,
                            self.t.muted,
                        )
                        .min_w(0.)
                        .shrink()
                        .wrap()
                        .wrap_anywhere(),
                    )
                    .child(state),
            )
            .child(
                self.label(
                    &task.title,
                    if self.compact { 20. } else { 24. },
                    700.,
                    self.t.ink,
                )
                .wrap()
                .wrap_anywhere(),
            )
            .child(self.rule());
        let body = if body.trim().is_empty() {
            "暂无描述"
        } else {
            body
        };
        let mut start = 0;
        let mut offset = 0;
        let mut heading = None;
        let mut fence: Option<&str> = None;
        let mut sections = 0;
        for line in body.split_inclusive('\n') {
            let end = offset;
            offset += line.len();
            let content = line.trim_start_matches(' ');
            if line.len() - content.len() > 3 {
                continue;
            }
            if let Some(marker) = fence {
                if content
                    .strip_prefix(marker)
                    .is_some_and(|rest| rest.trim_end().bytes().all(|b| b == marker.as_bytes()[0]))
                {
                    fence = None;
                }
                continue;
            }
            if content.starts_with("```") || content.starts_with("~~~") {
                let ch = content.as_bytes()[0];
                let len = content.bytes().take_while(|&b| b == ch).count();
                fence = Some(&content[..len]);
                continue;
            }
            let title = content.trim_start_matches('#');
            if !(1..=6).contains(&(content.len() - title.len()))
                || !title.starts_with(' ')
                || title.trim().is_empty()
            {
                continue;
            }
            if heading.is_some() || end > start {
                pane = pane.child(self.section(heading, &body[start..end]));
            }
            start = offset;
            let title = title.trim();
            let prefix = title.trim_end_matches('#');
            heading = Some(if prefix.ends_with(' ') {
                prefix.trim_end()
            } else {
                title
            });
            sections += 1;
            if sections == 128 {
                break;
            }
        }
        pane.child(self.section(heading, &body[start..]))
    }

    fn section(&self, heading: Option<&str>, body: &str) -> El {
        let mut section = col().gap(space::XS);
        if let Some(title) = heading {
            section = section.child(
                self.label(title, 17., 650., self.t.ink)
                    .wrap()
                    .wrap_anywhere(),
            );
        }
        let body = body.trim_matches(['\r', '\n']);
        if !body.is_empty() {
            section = section.child(
                self.label(body, 15., 400., self.t.ink)
                    .wrap()
                    .wrap_anywhere(),
            );
        }
        section
    }
}
