use super::*;
use crate::cli::setup::*;
use cloudiful_ui::secure_field;

impl View<'_> {
    fn note(&self, value: impl Into<String>) -> El {
        self.label(value, 14., 450., self.t.ink)
            .wrap()
            .wrap_anywhere()
    }
    fn hint(&self, value: impl Into<String>) -> El {
        self.label(value, 13., 400., self.t.muted)
            .wrap()
            .wrap_anywhere()
    }
    fn go(&self, name: &'static str, to: Screen) -> El {
        secondary(name)
            .key(name)
            .on_press(move |s: &mut Workspace| s.navigate(to))
            .build(&self.k)
    }
    fn line(&self) -> El {
        row().gap(10.).items_center()
    }
    pub(super) fn setup(&self, width: f32) -> El {
        col()
            .fill(self.t.bg)
            .w_full()
            .h_full()
            .items_center()
            .child(self.panel().key("setup").w(width.min(760.)).h_full())
    }
    fn read_only(&self) -> El {
        let open = self.s.setup.show_read_only_help;
        row()
            .key("read-only")
            .gap(6.)
            .items_center()
            .h(26.)
            .role("button")
            .label(if open {
                "收起只读说明"
            } else {
                "查看只读说明"
            })
            .focusable(true)
            .focus_ring(2., 2., self.t.accent)
            .press_on_return()
            .on_press(|s: &mut Workspace| {
                s.setup.show_read_only_help = !s.setup.show_read_only_help
            })
            .child(self.hint("只读"))
            .child(
                el().w(18.)
                    .h(18.)
                    .radius(self.t.radius_pill)
                    .fill(self.t.active)
                    .center()
                    .child(self.label(if open { "×" } else { "i" }, 12., 700., self.t.accent)),
            )
    }
    fn progress(&self) -> El {
        let tools = matches!(
            self.s.setup.screen,
            Screen::Tools | Screen::Preview | Screen::Review
        );
        let mut steps = row().gap(12.);
        for (second, name) in [(false, "1   选择任务平台"), (true, "2   选择开发工具")]
        {
            let active = tools == second;
            steps = steps.child(
                col()
                    .grow(1.)
                    .gap(7.)
                    .child(self.label(
                        name,
                        if self.compact { 16. } else { 18. },
                        650.,
                        if active { self.t.accent } else { self.t.muted },
                    ))
                    .child(el().h(3.).radius(self.t.radius_sm).fill(if active {
                        self.t.accent
                    } else {
                        self.t.line
                    })),
            );
        }
        steps
    }
    fn panel(&self) -> El {
        let s = &self.s.setup;
        let title = match s.screen {
            Screen::Platform => "管理任务平台",
            Screen::Confirm => "确认设置",
            Screen::Connection => "验证结果",
            Screen::Tools => "管理开发工具",
            Screen::Preview => "确认工具变更",
            Screen::Review => "设置结果",
            _ => "环境检测",
        };
        let padding = if self.compact { 12. } else { 18. };
        let mut bar =
            self.line()
                .padding(padding)
                .child(self.label("Phasegent", 18., 700., self.t.ink));
        let mut root = col().on_key_preview(|s: &mut Workspace, event, _| {
            if s.setup.show_read_only_help && event.key == rune::Key::Escape {
                s.setup.show_read_only_help = false;
                return true;
            }
            false
        });
        if s.job.is_some() {
            return root.child(bar).child(
                col()
                    .key("setup-busy")
                    .grow(1.)
                    .center()
                    .child(self.note("正在处理，请勿关闭窗口…")),
            );
        }
        let help = managed() && s.show_read_only_help;
        bar = bar.child(if help {
            self.hint("要修改设置，请从桌面独立启动。")
                .grow(1.)
                .min_w(0.)
                .shrink()
        } else {
            el().grow(1.)
        });
        if managed() {
            bar = bar.child(self.read_only());
        }
        let exit = if s.guide {
            "进入工作台"
        } else {
            "返回工作台"
        };
        bar = bar.child(if s.screen == Screen::Review && s.report.is_some() {
            primary(exit)
                .key("finish")
                .control_size(rune_kit::ControlSize::Large)
                .on_press(|s: &mut Workspace| s.navigate(Screen::Tasks))
                .build(&self.k)
        } else {
            self.go(exit, Screen::Tasks)
        });
        root = root.child(bar);
        if s.guide && s.screen != Screen::Start {
            root = root.child(
                row()
                    .key("steps")
                    .child(el().w(padding))
                    .child(self.progress().grow(1.))
                    .child(el().w(padding)),
            );
        }
        let mut body = col()
            .key(format!("setup-{:?}", s.screen))
            .grow(1.)
            .min_h(0.)
            .shrink()
            .padding(padding)
            .gap(if self.compact { 8. } else { 12. })
            .scroll(ScrollSpec::default());
        if !s.guide || !matches!(s.screen, Screen::Platform | Screen::Tools) {
            body = body.child(self.label(title, 20., 650., self.t.ink));
        }
        if let Some(error) = s.error {
            body = body.child(
                self.note(error)
                    .key("setup-error")
                    .fill(self.t.active)
                    .padding(8.),
            );
        }
        if let Some(report) = &s.report
            && (report.overridden
                || (report.configured
                    && matches!(
                        s.screen,
                        Screen::Platform | Screen::Confirm | Screen::Connection
                    )))
        {
            body = body.child(self.note(&report.summary));
        }
        if s.report.is_none() {
            body = body.child(
                self.line()
                    .child(
                        primary("重新检测")
                            .key("detect")
                            .on_press(|s: &mut Workspace| s.start_setup(Action::Detect))
                            .build(&self.k),
                    )
                    .child(self.hint("请检查 CLI 版本及配置权限")),
            );
            if !matches!(s.screen, Screen::Connection | Screen::Review) {
                return root.child(body);
            }
        }
        body = match s.screen {
            Screen::Platform => self.platform(body),
            Screen::Confirm => {
                let impact = if s.forgejo {
                    "将替换已有的 Forgejo 实例、仓库和 PAT。"
                } else {
                    "将个人默认平台改为 Local。"
                };
                let save = primary("保存并验证")
                    .key("save")
                    .disabled(managed())
                    .on_press(Workspace::submit)
                    .build(&self.k);
                if s.forgejo {
                    body = body.child(self.note(s.target.name()));
                }
                body.child(self.note(impact)).child(
                    self.line()
                        .child(self.go("取消", Screen::Platform))
                        .child(save),
                )
            }
            Screen::Connection => self.connection(body),
            Screen::Tools | Screen::Preview => self.tools(body),
            Screen::Review => self.review(body),
            _ => body,
        };
        root.child(body)
    }
    fn platform(&self, mut body: El) -> El {
        let s = &self.s.setup;
        let mut choices = row().gap(12.);
        for (f, name) in [(false, "本机 · Local"), (true, "Forgejo 仓库")] {
            let selected = f == s.forgejo;
            choices = choices.child(
                self.line()
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .padding(if self.compact { 10. } else { 14. })
                    .key(name)
                    .role("button")
                    .label(format!("{name}{}", if selected { "，已选" } else { "" }))
                    .focusable(true)
                    .focus_ring(2., 0., self.t.accent)
                    .press_on_return()
                    .fill(if selected { self.t.active } else { self.t.side })
                    .radius(self.t.radius)
                    .on_press(move |s: &mut Workspace| {
                        if s.setup.forgejo != f {
                            s.setup.choose(f)
                        }
                    })
                    .child(self.label(name, 15., 600., self.t.ink).grow(1.))
                    .child(self.label(
                        if selected { "已选" } else { "" },
                        13.,
                        600.,
                        self.t.accent,
                    )),
            );
        }
        body = body.child(choices);
        if s.forgejo {
            body = body
                .child(
                    field(&s.base)
                        .key("base")
                        .label("HTTPS 实例地址 · 不含 /api/v1")
                        .placeholder("https://git.example.com")
                        .max_len(512)
                        .on_edit(|s: &mut Workspace| &mut s.setup.base)
                        .build(&self.k),
                )
                .child(
                    field(&s.repo)
                        .key("repo")
                        .label("仓库")
                        .placeholder("owner/repo")
                        .max_len(256)
                        .on_edit(|s: &mut Workspace| &mut s.setup.repo)
                        .build(&self.k),
                )
                .child(
                    secure_field(&s.pat)
                        .key("pat")
                        .label("个人访问令牌（PAT）")
                        .placeholder("验证已有连接时留空")
                        .max_len(512)
                        .on_edit(|s: &mut Workspace| &mut s.setup.pat)
                        .build(&self.k),
                );
        }
        body.child(
            self.line()
                .child(
                    primary("预览设置")
                        .control_size(rune_kit::ControlSize::Large)
                        .key("preview")
                        .on_press(|s: &mut Workspace| s.setup.preview())
                        .build(&self.k),
                )
                .child(
                    secondary("验证已有连接")
                        .key("check")
                        .disabled(!s.pat.text.is_empty())
                        .on_press(Workspace::check_existing)
                        .build(&self.k),
                )
                .child(el().grow(1.))
                .child(self.go(
                    if s.guide {
                        "暂不设置，继续"
                    } else {
                        "管理开发工具"
                    },
                    Screen::Tools,
                )),
        )
    }
    fn summary(&self, mut body: El) -> El {
        let s = &self.s.setup;
        if s.verification.is_some() || s.save.is_some() {
            body = body.child(self.note(s.target.name()));
        }
        for (label, result, write) in [
            (
                if s.target == Target::Local {
                    "保存个人偏好"
                } else {
                    "保存连接"
                },
                s.save,
                true,
            ),
            ("只读验证", s.verification, false),
            ("设置个人偏好", s.preference, true),
        ] {
            if let Some(result) = result {
                body = body.child(self.note(format!(
                    "{label}：{}",
                    match result {
                        Ok(()) => "成功",
                        Err(crate::cli::DENIED) => crate::cli::DENIED,
                        Err(e) if !write => e,
                        Err(_) => "结果未确认，请先重新检测",
                    }
                )));
            }
        }
        body
    }
    fn connection(&self, body: El) -> El {
        let s = &self.s.setup;
        let mut body = self.summary(body);
        let offer_preference = s.target != Target::Local
            && s.report
                .as_ref()
                .is_some_and(|r| r.personal.as_deref() != Some("forgejo"));
        if s.verification != Some(Ok(())) {
            body = body.child(
                self.line().child(
                    (if s.report.is_some() {
                        primary("重试验证")
                    } else {
                        secondary("重试验证")
                    })
                    .key("retry-check")
                    .on_press(|s: &mut Workspace| {
                        s.start_setup(Action::Verify(s.setup.target.clone()))
                    })
                    .build(&self.k),
                ),
            );
        } else if offer_preference {
            body = body.child(
                self.line().child(
                    primary("设为个人默认平台：Forgejo")
                        .key("prefer")
                        .disabled(managed() || s.preference == Some(Ok(())))
                        .on_press(|s: &mut Workspace| s.start_setup(Action::Prefer))
                        .build(&self.k),
                ),
            );
        }
        body.child(
            self.line()
                .child(self.go("返回平台", Screen::Platform))
                .child(
                    if s.report.is_some() && s.verification == Some(Ok(())) && !offer_preference {
                        let (label, screen) = if s.guide {
                            ("下一步", Screen::Tools)
                        } else {
                            ("完成", Screen::Tasks)
                        };
                        primary(label)
                            .key("next")
                            .on_press(move |s: &mut Workspace| s.navigate(screen))
                            .build(&self.k)
                    } else {
                        self.go(
                            if s.guide {
                                "下一步"
                            } else {
                                "管理开发工具"
                            },
                            Screen::Tools,
                        )
                    },
                ),
        )
    }
    fn tools(&self, mut body: El) -> El {
        let s = &self.s.setup;
        let preview = s.screen == Screen::Preview;
        let report = s.report.as_ref().unwrap();
        for (i, slot) in SLOTS.iter().enumerate() {
            if preview {
                if let Some(change) = s.plan[i] {
                    body = body
                        .child(self.note(format!("{}   ·   {}", slot.name, change.label())))
                        .child(self.hint(slot.destination()));
                }
                continue;
            }
            let status = report.slots[i];
            let mut line = self
                .line()
                .padding(8.)
                .fill(if s.plan[i].is_some() {
                    self.t.active
                } else {
                    self.t.side
                })
                .radius(self.t.radius)
                .child(self.note(slot.name).grow(1.))
                .child(self.hint(status.label()));
            for change in [Change::Install, Change::Remove] {
                if !change.allowed(i, status) {
                    continue;
                }
                let selected = s.plan[i] == Some(change);
                line = line.child(
                    secondary(if selected {
                        format!("已选 · {}", change.label())
                    } else {
                        change.label().to_owned()
                    })
                    .key(format!("{i}-{}", change.label()))
                    .on_press(move |s: &mut Workspace| {
                        s.setup.plan[i] = (!selected).then_some(change)
                    })
                    .build(&self.k),
                );
            }
            body = body.child(line);
        }
        if preview {
            body.child(
                self.line().child(self.go("返回选择", Screen::Tools)).child(
                    primary("确认执行")
                        .key("apply")
                        .disabled(managed())
                        .on_press(|s: &mut Workspace| s.start_setup(Action::Tools(s.setup.plan)))
                        .build(&self.k),
                ),
            )
        } else {
            body.child(
                self.line()
                    .child(self.go("返回平台", Screen::Platform))
                    .child(
                        secondary("重新检测")
                            .key("refresh-tools")
                            .on_press(|s: &mut Workspace| s.start_setup(Action::Detect))
                            .build(&self.k),
                    )
                    .child(el().grow(1.))
                    .child(
                        primary(if s.plan.iter().any(Option::is_some) {
                            "预览变更"
                        } else {
                            "查看结果"
                        })
                        .key("preview-tools")
                        .control_size(rune_kit::ControlSize::Large)
                        .on_press(|s: &mut Workspace| {
                            s.navigate(if s.setup.plan.iter().any(Option::is_some) {
                                Screen::Preview
                            } else {
                                Screen::Review
                            })
                        })
                        .build(&self.k),
                    ),
            )
        }
    }
    fn review(&self, body: El) -> El {
        let s = &self.s.setup;
        let mut body = self.summary(body);
        if s.results.iter().all(Option::is_none) && s.save.is_none() && s.verification.is_none() {
            body = body.child(self.hint("未做更改"));
        }
        let mut next = Vec::new();
        for (i, result) in s.results.iter().enumerate() {
            if let Some((change, outcome)) = result {
                let status = s.report.as_ref().map_or(Status::Unknown, |r| r.slots[i]);
                let expected = if *change == Change::Install {
                    Status::Current
                } else {
                    Status::Missing
                };
                let message = match outcome {
                    Ok(()) if status == expected => {
                        let action = SLOTS[i].restart();
                        if *change == Change::Install && !next.contains(&action) {
                            next.push(action);
                        }
                        let state = if *change == Change::Remove {
                            "已卸载"
                        } else {
                            status.label()
                        };
                        body = body.child(self.note(format!("{}：{state}", SLOTS[i].name)));
                        continue;
                    }
                    Ok(()) => "结果未确认",
                    Err(crate::cli::DENIED) => crate::cli::DENIED,
                    Err("未执行") => "未执行",
                    Err(_) => "失败或中断，请检查文件归属后重新选择",
                };
                body = body.child(self.note(format!(
                    "{} · {}：{message}   ·   {}",
                    SLOTS[i].name,
                    change.label(),
                    status.label()
                )));
            }
        }
        if !next.is_empty() {
            body = body.child(self.hint(next.join(" · ")));
        }
        body.child(
            self.line()
                .child(self.go("返回开发工具", Screen::Tools))
                .child(self.go("任务平台", Screen::Platform)),
        )
    }
}
