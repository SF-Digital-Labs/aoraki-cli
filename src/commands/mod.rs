mod config_cmd;
mod connect;
mod default_remote;
mod deploy;
mod deploys;
mod doctor;
mod gpus;
mod launch;
mod link;
mod login;
mod logout;
mod logs;
mod open;
mod rename;
mod restart;
mod run;
mod status;
pub mod update;
mod whoami;

use crate::cli::{Cli, Command};
use anyhow::Result;

pub fn dispatch(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Login {
            remote,
            url,
            no_browser,
        } => login::run(remote, url, no_browser),
        Command::Logout { remote } => logout::run(remote),
        Command::Rename { old, new } => rename::run(old, new),
        Command::Whoami { remote, default } => whoami::run(remote, default),
        Command::Default { remote } => default_remote::run(remote),
        Command::Link => link::run(),
        Command::Connect { provider } => connect::run(provider),
        Command::Deploy { env, git_ref, gpu } => deploy::run(env, git_ref, gpu),
        Command::Launch {
            image,
            port,
            name,
            env,
            size,
            domain,
            gpu,
            remote,
        } => launch::run(launch::LaunchArgs {
            image,
            port,
            name,
            env,
            size,
            domain,
            gpu,
            remote,
        }),
        Command::Gpus { remote } => gpus::run(remote),
        Command::GpuLogs {
            id,
            follow,
            lines,
            since,
            timestamps,
            remote,
        } => gpus::logs(
            id,
            gpus::LogsOpts {
                follow,
                lines,
                since,
                timestamps,
            },
            remote,
        ),
        Command::Logs {
            env,
            target,
            app,
            follow,
            since,
            previous,
            lines,
        } => logs::run(env, target, app, follow, since, previous, lines),
        Command::Deploys { env, limit } => deploys::run(env, limit),
        Command::Status { env } => status::run(env),
        Command::Run { env, cmd } => run::run(env, cmd),
        Command::Restart { env } => restart::run(env),
        Command::Open { env } => open::run(env),
        Command::Doctor { env } => doctor::run(env),
        Command::Update { check } => update::run(check),
        Command::Config { env } => config_cmd::run(env),
    }
}
