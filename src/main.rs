mod auth;
mod body_file;
mod branch_links;
mod branch_naming;
mod cli;
mod command;
mod config;
mod config_migrate;
mod config_snapshot;
mod config_upgrade;
mod config_write;
mod git_runner;
mod hooks;
mod host_context;
mod lifecycle;
mod lifecycle_auto;
mod notifications;
mod output;
mod pagination;
mod plugin;
mod policy;
mod record;
mod remote;
mod skill_install;
mod task_identity;
mod time_tracking;
mod time_tracking_cli;
mod workflow;
mod worktree;

mod infra;
mod providers;

#[cfg(test)]
mod config_tests;

#[cfg(test)]
mod worktree_tests;

#[cfg(test)]
mod worktree_cli_tests;

#[cfg(test)]
mod plugin_tests;

#[cfg(target_os = "linux")]
fn check_pi_metadata() -> i32 {
    use rustix::fs::{FileType, OFlags, fcntl_getfl, flistxattr_query, fstat};
    use std::io::{Write, stdin, stdout};

    let file = stdin();
    if fstat(&file).is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode).is_file())
        && fcntl_getfl(&file).is_ok_and(|flags| !flags.intersects(OFlags::ACCMODE | OFlags::PATH))
        && flistxattr_query(&file) == Ok(0)
        && stdout()
            .write_all(b"phasegent:pi:metadata:v1:empty\n")
            .is_ok()
    {
        0
    } else {
        1
    }
}

#[derive(Clone, Copy)]
enum PiOperation {
    Isolate,
    Verify,
}

fn pi_operation() -> Option<PiOperation> {
    match std::env::args_os().nth(1)?.to_str()? {
        "__pi_isolate_v1" => Some(PiOperation::Isolate),
        "__pi_verify_v1" => Some(PiOperation::Verify),
        _ => None,
    }
}

fn main() {
    match pi_operation() {
        Some(PiOperation::Isolate) => std::process::exit(cli::worktree::pi::run()),
        Some(PiOperation::Verify) => std::process::exit(cli::worktree::pi::verify()),
        None => {}
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(target_os = "linux")]
    if args
        .first()
        .is_some_and(|arg| arg == "__pi_check_metadata_v1")
    {
        std::process::exit(if args.len() == 1 {
            check_pi_metadata()
        } else {
            1
        });
    }
    std::process::exit(cli::run(args));
}
