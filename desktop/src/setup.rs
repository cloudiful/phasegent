use crate::{Workspace, cli::setup::*};
use cloudiful_ui::secure_edit;
use rune::TextEdit;
use std::sync::{
    atomic::Ordering,
    mpsc::{self, Receiver, TryRecvError},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Screen {
    Start,
    Tasks,
    Platform,
    Confirm,
    Connection,
    Tools,
    Preview,
    Review,
}

pub struct Setup {
    pub guide: bool,
    pub show_read_only_help: bool,
    pub screen: Screen,
    pub job: Option<Receiver<Reply>>,
    pub report: Option<Report>,
    pub error: Option<&'static str>,
    pub forgejo: bool,
    pub base: TextEdit,
    pub repo: TextEdit,
    pub pat: TextEdit,
    pub target: Target,
    pub save: Option<Result<(), &'static str>>,
    pub verification: Option<Result<(), &'static str>>,
    pub preference: Option<Result<(), &'static str>>,
    pub plan: Plan,
    pub results: [Option<(Change, Result<(), &'static str>)>; 5],
}
impl Setup {
    pub fn new() -> Self {
        Self {
            guide: true,
            show_read_only_help: false,
            screen: Screen::Start,
            job: None,
            report: None,
            error: None,
            forgejo: false,
            base: TextEdit::new(""),
            repo: TextEdit::new(""),
            pat: secure_edit(""),
            target: Target::Local,
            save: None,
            verification: None,
            preference: None,
            plan: [None; 5],
            results: [None; 5],
        }
    }
    pub fn choose(&mut self, forgejo: bool) {
        self.forgejo = forgejo;
        self.pat = secure_edit("");
        self.error = None;
    }
    pub fn draft(&self) -> Result<Target, &'static str> {
        if self.forgejo {
            Target::forgejo(&self.base.text, &self.repo.text)
        } else {
            Ok(Target::Local)
        }
    }
    pub fn preview(&mut self) {
        match self.draft() {
            Err(e) => self.error = Some(e),
            Ok(_)
                if self.forgejo
                    && (self.pat.text.is_empty()
                        || self.pat.text.len() > 512
                        || !self.pat.text.bytes().all(|b| b.is_ascii_graphic())) =>
            {
                self.error = Some("请输入有效 PAT，不能含空格或换行")
            }
            Ok(target) => {
                self.target = target;
                self.show_read_only_help = false;
                self.screen = Screen::Confirm;
                self.error = None;
                self.reset_results();
            }
        }
    }
    fn reset_results(&mut self) {
        self.save = None;
        self.verification = None;
        self.preference = None;
    }
}
impl Workspace {
    pub fn navigate(&mut self, screen: Screen) {
        if self.setup.job.is_some() || self.update_state == crate::update::State::Applying {
            return;
        }
        self.setup.pat = secure_edit("");
        self.setup.error = None;
        self.setup.show_read_only_help = false;
        let from = self.setup.screen;
        self.setup.screen = screen;
        if !matches!(screen, Screen::Tools | Screen::Preview) {
            self.setup.plan = [None; 5];
        }
        if screen == Screen::Tasks {
            self.setup.guide = false;
            self.trees = false;
            self.browse(1);
        } else if from == Screen::Tasks {
            if let Some(job) = self.job.take() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            self.queued = None;
            self.list = None;
            self.detail = None;
            self.selected = None;
            self.start_setup(Action::Detect);
        }
    }
    pub fn submit(&mut self) {
        if self.setup.screen != Screen::Confirm || self.setup.job.is_some() || managed() {
            return;
        }
        let token = self
            .setup
            .forgejo
            .then(|| std::mem::take(&mut self.setup.pat.text));
        self.start_setup(Action::Save(self.setup.target.clone(), token));
    }
    pub fn check_existing(&mut self) {
        match self.setup.draft() {
            Err(e) => self.setup.error = Some(e),
            Ok(target) => {
                self.setup.reset_results();
                self.start_setup(Action::Verify(target));
            }
        }
    }
    pub fn start_setup(&mut self, action: Action) {
        if self.update_state == crate::update::State::Applying {
            return;
        }
        let Some(wake) = self.wake.clone() else {
            return;
        };
        let s = &mut self.setup;
        if s.job.is_some() {
            return;
        }
        if !matches!(action, Action::Detect | Action::Verify(_))
            && (managed() || s.report.is_none())
        {
            return;
        }
        if matches!(action, Action::Prefer)
            && (s.screen != Screen::Connection
                || s.target == Target::Local
                || s.verification != Some(Ok(()))
                || s.preference == Some(Ok(())))
        {
            return;
        }
        if let Action::Tools(plan) = &action
            && (s.screen != Screen::Preview
                || plan != &s.plan
                || plan.iter().enumerate().any(|(i, c)| {
                    c.is_some_and(|c| !c.allowed(i, s.report.as_ref().unwrap().slots[i]))
                }))
        {
            return;
        }
        s.show_read_only_help = false;
        s.pat = secure_edit("");
        s.error = None;
        let (send, recv) = mpsc::sync_channel(1);
        s.job = Some(recv);
        std::thread::spawn(move || {
            let _ = send.send(execute(action));
            wake();
        });
    }
    pub fn poll_setup(&mut self) -> bool {
        let s = &mut self.setup;
        let Some(job) = &s.job else { return false };
        let reply = match job.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(_) => Reply {
                report: Err("操作中断，结果未知，请重新检测"),
                outcome: Outcome::Detected,
            },
        };
        s.job = None;
        s.report = match reply.report {
            Ok(report) => Some(report),
            Err(e) => {
                s.error = Some(e);
                None
            }
        };
        match reply.outcome {
            Outcome::Detected => {
                if s.screen == Screen::Start
                    && let Some(report) = &s.report
                {
                    if report.configured {
                        self.navigate(Screen::Tasks);
                    } else {
                        s.screen = Screen::Platform;
                    }
                } else if let Some(report) = &s.report {
                    if s.screen == Screen::Platform {
                        s.forgejo = report.personal.as_deref() == Some("forgejo");
                    }
                    for (i, item) in s.plan.iter_mut().enumerate() {
                        if item.is_some_and(|c| !c.allowed(i, report.slots[i])) {
                            *item = None;
                        }
                    }
                }
            }
            Outcome::Connection(target, saved, verified) => {
                s.target = target;
                if saved.is_some() {
                    s.save = saved;
                }
                s.verification = verified;
                s.screen = Screen::Connection;
            }
            Outcome::Preference(result) => {
                s.preference = Some(result);
            }
            Outcome::Tools(results) => {
                for (i, result) in results.into_iter().enumerate() {
                    if result.is_some() {
                        s.results[i] = result;
                    }
                }
                s.plan = [None; 5];
                s.screen = Screen::Review;
            }
        }
        true
    }
}
