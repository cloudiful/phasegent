use super::*;
use rune::{Icon, icon};

static MARK: Icon = Icon {
    name: "phasegent-mark",
    view: 24.,
    body: r#"<path fill="currentColor" d="M3 4h14l4 4-4 4H9l3-4H3zM3 10h6l-4 5v5H3zM8 15h10l-4 4H8z"/>"#,
};
static FOLDER: Icon = Icon {
    name: "project-folder",
    view: 20.,
    body: r#"<path d="M2 4h6l2 2h8v10H2z" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"/>"#,
};
static TASKS: Icon = Icon {
    name: "task-queue",
    view: 20.,
    body: r#"<path d="M2 5l2 2 4-4m2 2h8M2 14l2 2 4-4m2 2h8" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
pub(super) static BRANCH: Icon = Icon {
    name: "worktree",
    view: 20.,
    body: r#"<path d="M5 3v10m0 0c0-6 10-2 10-7" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/><circle cx="5" cy="15.5" r="2.4" fill="none" stroke="currentColor" stroke-width="1.7"/><circle cx="15" cy="4" r="2.4" fill="none" stroke="currentColor" stroke-width="1.7"/>"#,
};
static PLATFORM: Icon = Icon {
    name: "platform",
    view: 20.,
    body: r#"<path d="M2 6l8-4 8 4-8 4zM2 10l8 4 8-4M2 14l8 4 8-4" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static TOOLS: Icon = Icon {
    name: "developer-tools",
    view: 20.,
    body: r#"<path d="M5 6l-4 4 4 4m10-8 4 4-4 4M12 3L8 17" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

impl View<'_> {
    fn nav_item(&self, name: &'static str, glyph: &'static Icon, active: bool) -> El {
        let ink = if active { self.t.accent } else { self.t.muted };
        let item = row()
            .key(name)
            .role("button")
            .label(name)
            .focusable(true)
            .press_on_return()
            .focus_ring(2., 0., self.t.accent)
            .items_center()
            .gap(if self.rail { 10. } else { 6. })
            .px(if self.rail { 12. } else { 8. })
            .py(8.)
            .radius(self.t.radius)
            .child(icon(glyph, 17.).color(ink))
            .child(self.label(name, 14., if active { 650. } else { 500. }, ink));
        if active {
            item.fill(self.t.active)
        } else {
            item.hover_fill(self.t.line.alpha(0.45))
        }
    }

    pub(super) fn navigation(&self) -> El {
        let brand = row()
            .gap(space::SM)
            .items_center()
            .child(
                el().w(26.)
                    .h(26.)
                    .radius(7.)
                    .fill(self.t.accent)
                    .center()
                    .child(icon(&MARK, 22.).color(self.t.accent_ink)),
            )
            .child(self.label("Phasegent", 17., 720., self.t.ink));
        let project = row()
            .items_center()
            .gap(space::XS)
            .min_w(0.)
            .shrink()
            .child(icon(&FOLDER, 15.).color(self.t.muted))
            .child(
                self.label(&self.s.directory, 13., 450., self.t.muted)
                    .truncate()
                    .min_w(0.)
                    .shrink(),
            );
        let mut nav = if self.rail {
            col()
                .w(166.)
                .px(space::MD)
                .py(20.)
                .gap(space::XS)
                .child(brand.px(6.))
                .child(project.px(6.).py(8.))
                .child(el().h(14.))
        } else {
            row()
                .px(space::MD)
                .py(6.)
                .items_center()
                .gap(4.)
                .child(brand)
                .child(project.grow(1.).px(6.))
        }
        .fill(self.t.side);
        for (trees, name, glyph) in [(false, "任务", &TASKS), (true, "工作树", &BRANCH)] {
            nav = nav.child(self.nav_item(name, glyph, self.s.trees == trees).on_press(
                move |s: &mut Workspace| {
                    if s.trees != trees {
                        s.trees = trees;
                        s.browse(1);
                    } else {
                        s.reading = false;
                    }
                },
            ));
        }
        if self.rail {
            nav = nav.child(el().grow(1.));
            if let Some(report) = &self.s.setup.report
                && !report.overridden
            {
                nav = nav.child(
                    self.label(&report.summary, 12., 500., self.t.muted)
                        .wrap()
                        .wrap_anywhere()
                        .padding(space::SM),
                );
            }
            nav = nav.child(el().h(1.).fill(self.t.line)).child(el().h(6.));
        }
        for (name, glyph, screen) in [
            ("任务平台", &PLATFORM, Screen::Platform),
            ("开发工具", &TOOLS, Screen::Tools),
        ] {
            nav = nav.child(
                self.nav_item(name, glyph, false)
                    .on_press(move |s: &mut Workspace| s.navigate(screen)),
            );
        }
        nav
    }
}
