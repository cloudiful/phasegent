mod cli;
mod setup;
use setup::{Screen, Setup};
mod update;
mod view;

use cli::{Data, Entry, Page, ReadRequest};
use rune::{AppSpec, TextEdit};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver},
};

type Reply = Result<Data, &'static str>;

struct Job {
    cancel: Arc<AtomicBool>,
    reply: Receiver<Reply>,
}

struct Workspace {
    setup: Setup,
    directory: String,
    trees: bool,
    reading: bool,
    draft: TextEdit,
    query: String,
    filter: &'static str,
    page: u32,
    list: Option<Page>,
    selected: Option<u64>,
    detail: Option<Data>,
    error: Option<&'static str>,
    job: Option<Job>,
    queued: Option<ReadRequest>,
    wake: Option<rune::Waker>,
    update_client: Option<update::Client>,
    update_state: update::State,
    update_release: Option<update::AvailableUpdate>,
    update_receiver: Option<Receiver<update::Reply>>,
}

impl Workspace {
    fn new() -> Self {
        Self {
            setup: Setup::new(),
            directory: std::env::current_dir()
                .map(|p| {
                    p.file_name()
                        .unwrap_or(p.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                })
                .unwrap_or_default(),
            trees: false,
            reading: false,
            draft: TextEdit::new(""),
            query: String::new(),
            filter: "open",
            page: 1,
            list: None,
            selected: None,
            detail: None,
            error: None,
            job: None,
            queued: None,
            wake: None,
            update_client: update::configured(),
            update_state: update::State::Idle,
            update_release: None,
            update_receiver: None,
        }
    }

    fn search(&mut self) {
        let query = self.draft.text.trim();
        if self.job.is_some() && self.query == query && self.page == 1 {
            return;
        }
        self.query = query.to_owned();
        self.browse(1);
    }

    fn browse(&mut self, page: u32) {
        self.reading = false;
        self.page = page;
        self.selected = None;
        self.detail = None;
        self.list = None;
        self.request(if self.trees {
            ReadRequest::Trees(page)
        } else {
            ReadRequest::Tasks {
                query: self.query.clone(),
                state: self.filter,
                page,
            }
        });
    }

    fn select(&mut self, number: u64) {
        if self.selected == Some(number) && self.error.is_none() {
            return;
        }
        self.selected = Some(number);
        self.detail = None;
        self.request(ReadRequest::Detail(number));
    }

    fn request(&mut self, request: ReadRequest) {
        self.error = None;
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
            self.queued = Some(request);
            return;
        }
        let Some(wake) = self.wake.clone() else {
            return;
        };
        let (send, reply) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job {
            cancel: cancel.clone(),
            reply,
        });
        std::thread::spawn(move || {
            let _ = send.send(cli::load(request, cancel));
            wake();
        });
    }

    fn poll(&mut self) -> bool {
        let Some(job) = &self.job else {
            return false;
        };
        let Ok(reply) = job.reply.try_recv() else {
            return false;
        };
        self.job = None;
        if let Some(next) = self.queued.take() {
            self.request(next);
            return true;
        }
        match reply {
            Err(error) => self.error = Some(error),
            Ok(Data::Page(page)) => {
                if let Some(Entry::Task(first)) = page.entries.first() {
                    self.select(first.number);
                }
                self.list = Some(page);
            }
            Ok(detail) => self.detail = Some(detail),
        }
        true
    }
}

fn main() {
    velopack::VelopackApp::build()
        .set_auto_apply_on_startup(false)
        .run();
    let mut spec = AppSpec::new("Phasegent", (1060., 700.), Workspace::new, view::workspace);
    spec.min_size = Some((600., 420.));
    spec.setup = Some(|s, wake| {
        s.wake = Some(wake.clone());
        s.start_update_check();
        s.start_setup(cli::setup::Action::Detect);
    });
    spec.poll = Some(|s, _, tx| {
        let (update_changed, quit) = s.poll_update();
        if quit {
            tx.quit();
        }
        let setup_changed = s.poll_setup();
        let task_changed = s.poll();
        update_changed || quit || setup_changed || task_changed
    });
    rune::run(spec);
}
