use serde_json::Value;
use std::{
    env,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub enum ReadRequest {
    Tasks {
        query: String,
        state: &'static str,
        page: u32,
    },
    Trees(u32),
    Detail(u64),
}

pub struct Task {
    pub number: u64,
    pub title: String,
    pub state: String,
}

pub enum Entry {
    Task(Task),
    Tree { branch: String, path: String },
}

pub struct Page {
    pub entries: Vec<Entry>,
    pub more: bool,
    pub total: Option<u64>,
    pub stale: bool,
    pub partial: bool,
}

pub enum Data {
    Page(Page),
    Detail {
        task: Task,
        body: String,
        project: String,
        stale: bool,
        partial: bool,
    },
}

fn installed() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?.canonicalize().ok()?;
    let home = env::home_dir()?;
    let mut dirs = vec![home.join(".cargo/bin"), home.join(".local/bin")];
    #[cfg(unix)]
    dirs.extend(["/usr/local/bin", "/usr/bin", "/opt/homebrew/bin"].map(PathBuf::from));
    #[cfg(windows)]
    dirs.push(home.join("AppData/Local/Programs/phasegent-cli"));
    dirs.into_iter()
        .filter(|p| p.is_absolute())
        .filter_map(|p| {
            p.join(format!("phasegent{}", env::consts::EXE_SUFFIX))
                .canonicalize()
                .ok()
        })
        .find(|p| p.is_file() && !p.starts_with(&cwd))
}

const INVALID: &str = "数据格式异常，请检查 CLI 版本";
const FAILED: &str = "读取失败，请检查项目配置、权限或网络";

pub fn load(request: ReadRequest, cancel: Arc<AtomicBool>) -> Result<Data, &'static str> {
    let mut cmd = Command::new(installed().ok_or("未找到已安装的 phasegent CLI")?);
    cmd.args(["--output", "json"]);
    match &request {
        ReadRequest::Tasks { query, state, page } => {
            cmd.args(["issue", "search"]);
            if query.is_empty() {
                cmd.arg("--all");
            } else {
                cmd.arg(format!("--query={query}"));
            }
            cmd.args([
                "--state",
                state,
                "--page",
                &page.to_string(),
                "--limit",
                "20",
            ]);
        }
        ReadRequest::Trees(page) => {
            cmd.args([
                "worktree",
                "list",
                "--no-sync",
                "--page",
                &page.to_string(),
                "--limit",
                "20",
            ]);
        }
        ReadRequest::Detail(number) => {
            cmd.args(["issue", "get", &number.to_string()]);
        }
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| FAILED)?;
    let output = child.stdout.take().ok_or(FAILED)?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        output
            .take(8 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => return Err(FAILED),
            Ok(Some(_)) if reader.is_finished() => break,
            Ok(_)
                if !cancel.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(45) =>
            {
                thread::sleep(Duration::from_millis(40))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("读取中断或超时");
            }
        }
    }
    let bytes = reader.join().map_err(|_| FAILED)?.map_err(|_| FAILED)?;
    let value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    decode(request, value).ok_or(INVALID)
}

fn task(v: &Value) -> Option<Task> {
    Some(Task {
        number: v["number"].as_u64().filter(|n| *n > 0)?,
        title: v["title"].as_str()?.to_owned(),
        state: match v["state"].as_str()? {
            "open" => "未关闭",
            "closed" => "已关闭",
            other => other,
        }
        .to_owned(),
    })
}

fn decode(request: ReadRequest, v: Value) -> Option<Data> {
    let stale = v["stale"] == true || v["data_source"] == "local_index";
    let partial = v["partial"] == true
        || v["body_truncated"] == true
        || v["errors"].as_array().is_some_and(|e| !e.is_empty());
    let page = match request {
        ReadRequest::Detail(number) => {
            let task = task(&v)?;
            return (task.number == number).then_some(Data::Detail {
                task,
                body: v["body"].as_str()?.to_owned(),
                project: v["project"]["name"].as_str().unwrap_or_default().to_owned(),
                stale,
                partial,
            });
        }
        ReadRequest::Tasks { page, .. } | ReadRequest::Trees(page) => page,
    };
    if v["page"] != page {
        return None;
    }
    let entries = v["items"]
        .as_array()?
        .iter()
        .map(|item| match request {
            ReadRequest::Trees(_) => Some(Entry::Tree {
                branch: item["branch"].as_str().unwrap_or("无分支").to_owned(),
                path: item["worktree_path"].as_str()?.to_owned(),
            }),
            _ => task(item).map(Entry::Task),
        })
        .collect::<Option<_>>()?;
    Some(Data::Page(Page {
        entries,
        more: v["has_more"].as_bool()?,
        total: v["total_count"].as_u64(),
        stale,
        partial,
    }))
}
