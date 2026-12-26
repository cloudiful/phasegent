use super::{AtomicBool, Command, DENIED, INVALID, Value, env, installed, run, task};
use url::Url;

type Result<T> = std::result::Result<T, &'static str>;
const UNCERTAIN: &str = "未确认，请重新检测并检查权限";

pub fn managed() -> bool {
    [
        "PHASEGENT_SESSION_ID",
        "PHASEGENT_ROLE",
        "PHASEGENT_BROKER_ADDR",
        "PHASEGENT_BROKER_TOKEN",
        "OPENCODE_SESSION_ID",
        "PI_SESSION_ID",
        "PI_SESSION_FILE",
        "PI_CODING_AGENT",
        "AI_AGENT",
        "CODEX_SESSION_ID",
        "CODEX_THREAD_ID",
        "CODEX_TOOL_CALL_ID",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_CHILD_SESSION",
    ]
    .iter()
    .any(|name| env::var_os(name).is_some())
}

#[derive(Clone, PartialEq)]
pub enum Target {
    Local,
    Forgejo { base: String, repo: String },
}
impl Target {
    pub fn forgejo(base: &str, repo: &str) -> Result<Self> {
        let invalid = "请输入 HTTPS 实例地址，不含凭据、查询、片段或 /api/v1";
        let base = base.trim();
        let url = Url::parse(base).map_err(|_| invalid)?;
        if !base.starts_with("https://")
            || base.starts_with("https:///")
            || base.contains(['@', '\\', '?', '#'])
            || base.chars().any(|c| c.is_control() || c.is_whitespace())
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path().trim_end_matches('/').ends_with("/api/v1")
        {
            return Err(invalid);
        }
        let repo = repo.trim();
        if repo.split('/').count() != 2
            || repo.starts_with('-')
            || repo.split('/').any(|s| {
                s.is_empty()
                    || s.starts_with('.')
                    || s.ends_with('.')
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
        {
            return Err("仓库格式应为 owner/repo，仅限英文字母、数字和 - _ .");
        }
        Ok(Self::Forgejo {
            base: url.as_str().trim_end_matches('/').to_owned(),
            repo: repo.to_owned(),
        })
    }
    pub fn name(&self) -> String {
        match self {
            Self::Local => "Local · 本机".into(),
            Self::Forgejo { base, repo } => format!("Forgejo · {base} · {repo}"),
        }
    }
    fn provider(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Forgejo { .. } => "forgejo",
        }
    }
    fn scope(&self, cmd: &mut Command) {
        cmd.args(["--provider", self.provider()]);
        if let Self::Forgejo { base, repo } = self {
            cmd.args(["--api-base", base, "--repository", repo]);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Status {
    Current,
    Missing,
    Stale,
    Incomplete,
    Unknown,
}
impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Current => "已是最新",
            Self::Missing => "未安装",
            Self::Stale => "版本不同",
            Self::Incomplete => "不完整",
            Self::Unknown => "未知 · 已保护",
        }
    }
}
#[derive(Clone, Copy)]
pub struct Slot {
    pub name: &'static str,
    key: &'static str,
    project: bool,
}
impl Slot {
    pub fn destination(self) -> String {
        let path = match (self.key, self.project) {
            ("skill", _) => ".agents/skills/phasegent",
            ("pi_extension", _) => "Pi 用户目录 / extensions/phasegent.js",
            (_, true) => ".opencode/plugins/phasegent-worktree.js",
            (_, false) => "用户配置目录 / opencode/plugins/phasegent-worktree.js",
        };
        if self.project
            && let Ok(dir) = env::current_dir()
        {
            return dir.join(path).display().to_string();
        }
        path.to_owned()
    }
    pub fn restart(self) -> &'static str {
        match self.key {
            "opencode_plugin" => "重启 OpenCode",
            "pi_extension" => "重启 Pi",
            _ => "重新加载 Skill",
        }
    }
    fn skill(self) -> bool {
        self.key == "skill"
    }
}
pub const SLOTS: [Slot; 5] = [
    Slot {
        name: "共享 Skill · 用户",
        key: "skill",
        project: false,
    },
    Slot {
        name: "共享 Skill · 项目",
        key: "skill",
        project: true,
    },
    Slot {
        name: "OpenCode 插件 · 用户",
        key: "opencode_plugin",
        project: false,
    },
    Slot {
        name: "OpenCode 插件 · 项目",
        key: "opencode_plugin",
        project: true,
    },
    Slot {
        name: "Pi 扩展 · 用户",
        key: "pi_extension",
        project: false,
    },
];
#[derive(Clone, Copy, PartialEq)]
pub enum Change {
    Install,
    Remove,
}
impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "安装 / 更新",
            Self::Remove => "卸载",
        }
    }
    pub fn allowed(self, i: usize, status: Status) -> bool {
        status != Status::Unknown
            && match self {
                Self::Install => status != Status::Current,
                Self::Remove => !SLOTS[i].skill() && status != Status::Missing,
            }
    }
}
pub type Plan = [Option<Change>; 5];
pub struct Report {
    pub configured: bool,
    pub overridden: bool,
    pub personal: Option<String>,
    pub summary: String,
    pub slots: [Status; 5],
}
fn provider(v: &Value) -> Result<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s)
            if !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') =>
        {
            Ok(Some(s.clone()))
        }
        _ => Err(INVALID),
    }
}
fn command(write: bool) -> Result<Command> {
    if write && managed() {
        return Err(DENIED);
    }
    let mut cmd =
        Command::new(installed().ok_or("未找到 phasegent CLI，请安装至用户或系统程序目录后重试")?);
    cmd.args(["--output", "json"]);
    Ok(cmd)
}
fn invoke(cmd: Command, token: Option<String>) -> Result<Value> {
    run(cmd, token, &AtomicBool::new(false))
}
fn doctor() -> Result<Report> {
    let mut cmd = command(false)?;
    cmd.arg("doctor");
    let v = invoke(cmd, None)?;
    let admin = v["roles"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["role"] == "admin"))
        .ok_or(INVALID)?;
    let global = provider(v.get("global_default_provider").ok_or(INVALID)?)?;
    let personal = provider(admin.get("provider").ok_or(INVALID)?)?;
    let redmine = admin["redmine_credential"]["present"]
        .as_bool()
        .ok_or(INVALID)?;
    let mut summary = format!(
        "个人：{}",
        personal.as_deref().unwrap_or(if redmine {
            "未设置（已有 Redmine 凭据）"
        } else {
            "未设置"
        })
    );
    if let Some(name) = &global {
        summary.push_str(&format!("   ·   全局优先：{name}"));
    }
    let mut overridden = global.is_some();
    for key in ["PHASEGENT_PROVIDER", "PHASEGENT_DEFAULT_PROVIDER"] {
        if let Ok(value) = env::var(key)
            && (key == "PHASEGENT_PROVIDER" || !value.trim().is_empty())
        {
            let name = match value.trim() {
                s @ ("local" | "forgejo" | "gitea" | "github" | "gitlab" | "jira" | "linear"
                | "redmine") => s,
                _ => "未知",
            };
            summary.push_str(&format!("   ·   环境优先：{key}={name}"));
            overridden = true;
            break;
        }
    }
    let home_project = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|p| !p.is_empty())
        .and_then(|p| std::fs::canonicalize(p).ok())
        .is_some_and(|home| env::current_dir().is_ok_and(|cwd| cwd == home));
    let slots = SLOTS.map(|s| {
        if home_project && s.skill() && s.project {
            return Status::Unknown;
        }
        match v["integrations"][s.key][if s.project { "project" } else { "global" }].as_str() {
            Some("missing") => Status::Missing,
            Some("current") => Status::Current,
            Some("stale") => Status::Stale,
            Some("incomplete") => Status::Incomplete,
            _ => Status::Unknown,
        }
    });
    Ok(Report {
        configured: redmine || personal.is_some() || overridden,
        overridden,
        personal,
        summary,
        slots,
    })
}
fn save(target: &Target, token: Option<String>) -> Result<()> {
    let mut cmd = command(true)?;
    cmd.args(["admin", "auth", "setup"]);
    target.scope(&mut cmd);
    if target != &Target::Local {
        if !token.as_ref().is_some_and(|s| {
            !s.is_empty() && s.len() <= 512 && s.bytes().all(|b| b.is_ascii_graphic())
        }) {
            return Err("请重新输入有效 PAT");
        }
        cmd.arg("--stdin");
    }
    let v = invoke(cmd, token)?;
    (v["configured"] == true && v["role"] == "admin" && v["provider"] == target.provider())
        .then_some(())
        .ok_or(INVALID)
}
fn verify(target: &Target) -> Result<()> {
    let mut cmd = command(false)?;
    target.scope(&mut cmd);
    cmd.args(["issue", "search", "--all", "--limit", "1"]);
    let v = invoke(cmd, None)?;
    (v["page"] == 1
        && v["limit"] == 1
        && v["has_more"].is_boolean()
        && v["items"]
            .as_array()
            .is_some_and(|items| items.len() <= 1 && items.iter().all(|i| task(i).is_some()))
        && v.get("data_source").is_none()
        && v.get("stale").is_none_or(|x| x == false)
        && v.get("partial").is_none_or(|x| x == false)
        && v.get("errors").is_none())
    .then_some(())
    .ok_or(INVALID)
}
fn prefer() -> Result<()> {
    let mut cmd = command(true)?;
    cmd.args(["admin", "config", "set", "PHASEGENT_PROVIDER", "forgejo"]);
    let v = invoke(cmd, None)?;
    (v["updated"] == true && v["setting"] == "PHASEGENT_PROVIDER" && v["role"] == "admin")
        .then_some(())
        .ok_or(INVALID)
}
fn apply(i: usize, change: Change) -> Result<()> {
    let mut cmd = command(true)?;
    let slot = SLOTS[i];
    cmd.args([
        if slot.skill() { "skill" } else { "plugin" },
        if change == Change::Install {
            "install"
        } else {
            "uninstall"
        },
    ]);
    if slot.project {
        cmd.arg("--project");
    }
    if slot.key == "pi_extension" {
        cmd.args(["--host", "pi"]);
    }
    let v = invoke(cmd, None)?;
    if !v["errors"].as_array().is_some_and(Vec::is_empty)
        || !v["warnings"].as_array().is_some_and(Vec::is_empty)
    {
        return Err("异常，请检查权限或文件归属");
    }
    let changed = |k: &str| v[k].as_array().is_some_and(|a| !a.is_empty());
    match change {
        Change::Remove => changed("removed"),
        Change::Install => changed("installed") || changed("updated") || changed("skipped"),
    }
    .then_some(())
    .ok_or(UNCERTAIN)
}

pub enum Action {
    Detect,
    Save(Target, Option<String>),
    Verify(Target),
    Prefer,
    Tools(Plan),
}
pub enum Outcome {
    Detected,
    Connection(Target, Option<Result<()>>, Option<Result<()>>),
    Preference(Result<()>),
    Tools([Option<(Change, Result<()>)>; 5]),
}
pub struct Reply {
    pub report: Result<Report>,
    pub outcome: Outcome,
}
pub fn execute(action: Action) -> Reply {
    let outcome = match action {
        Action::Detect => Outcome::Detected,
        Action::Save(t, token) => {
            let saved = save(&t, token);
            let checked = saved.is_ok().then(|| verify(&t));
            Outcome::Connection(t, Some(saved), checked)
        }
        Action::Verify(t) => {
            let checked = verify(&t);
            Outcome::Connection(t, None, Some(checked))
        }
        Action::Prefer => Outcome::Preference(prefer()),
        Action::Tools(plan) => {
            let mut stopped = false;
            let results = std::array::from_fn(|i| {
                plan[i].map(|change| {
                    let result = if stopped {
                        Err("未执行")
                    } else {
                        apply(i, change)
                    };
                    if matches!(result, Err(DENIED | "读取中断或超时")) {
                        stopped = true;
                    }
                    (change, result)
                })
            });
            Outcome::Tools(results)
        }
    };
    Reply {
        report: doctor(),
        outcome,
    }
}
