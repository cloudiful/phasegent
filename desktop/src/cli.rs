use serde_json::Value;
use std::{
    env,
    io::{Read, Write},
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

#[cfg(windows)]
fn windows_install_dir(home: &std::path::Path) -> Option<PathBuf> {
    let local = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join("AppData/Local"));
    let root = local.ancestors().last()?;
    let relative = local.strip_prefix(root).ok()?;
    if relative
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(
        root.canonicalize()
            .ok()?
            .join(relative)
            .join("Programs/phasegent-cli"),
    )
}

fn adjacent_installed(executable: &str) -> Option<PathBuf> {
    let current = env::current_exe().ok()?.canonicalize().ok()?;
    let locator = velopack::locator::auto_locate_app_manifest(
        velopack::locator::LocationContext::FromCurrentExe,
    )
    .ok()?;
    let dir = locator.get_current_bin_dir().canonicalize().ok()?;
    if current.parent() != Some(dir.as_path()) {
        return None;
    }
    let path = dir.join(executable);
    let resolved = path.canonicalize().ok()?;
    if resolved != path || !resolved.is_file() {
        return None;
    }
    Some(resolved)
}

fn installed() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?.canonicalize().ok()?;
    let home = env::home_dir()
        .filter(|p| p.is_absolute())?
        .canonicalize()
        .ok()?;
    let executable = format!("phasegent{}", env::consts::EXE_SUFFIX);
    let packaged = adjacent_installed(&executable);
    let dirs = [home.join(".cargo/bin"), home.join(".local/bin")].into_iter();
    #[cfg(windows)]
    let dirs = dirs.chain(windows_install_dir(&home));
    let user = dirs.map(|dir| dir.join(&executable)).find(|path| {
        (cwd == home || !path.starts_with(&cwd))
            && path.is_file()
            && path.canonicalize().is_ok_and(|resolved| resolved == *path)
    });
    #[cfg(unix)]
    let user = user.or_else(|| {
        ["/usr/local/bin", "/usr/bin", "/opt/homebrew/bin"]
            .into_iter()
            .filter_map(|dir| PathBuf::from(dir).join(&executable).canonicalize().ok())
            .find(|p| p.is_file() && !p.starts_with(&cwd))
    });
    packaged.or(user)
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
    decode(request, run(cmd, None, &cancel)?).ok_or(INVALID)
}

pub mod setup;
pub const DENIED: &str = "权限不足，请从非托管的个人会话启动";
fn run(
    mut cmd: Command,
    input: Option<String>,
    cancel: &AtomicBool,
) -> Result<Value, &'static str> {
    let mut child = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| FAILED)?;
    let sent = input.is_none_or(|token| {
        child
            .stdin
            .take()
            .is_some_and(|mut pipe| pipe.write_all(token.as_bytes()).is_ok())
    });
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
            Ok(Some(status)) if status.code() == Some(3) => return Err(DENIED),
            Ok(Some(status)) if !status.success() || !sent => return Err(FAILED),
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
    if bytes.len() == 8 * 1024 * 1024 {
        return Err(INVALID);
    }
    serde_json::from_slice(&bytes).map_err(|_| INVALID)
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
