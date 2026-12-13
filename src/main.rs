mod aoraki;
mod cli;
mod commands;
mod config;
mod console;
mod context;
mod gateway;
mod hook;
mod prog;
mod ssh;
mod update_notice;
mod util;
mod wp;

use clap::Parser;

fn main() {
    // `aoraki @shop plugin list`, `aoraki wp …`, a WP-CLI word: not clap's
    // (WP-CLI spec §3.1). Everything else parses as before.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if let Some(inv) = wp::invocation(&args) {
        let notice = update_notice::start();
        let code = wp::execute(&inv);
        if let Some(notice) = notice {
            notice.finish();
        }
        std::process::exit(code);
    }
    let cli = cli::Cli::parse();
    // `aoraki update` reports versions itself.
    let notice = (!matches!(cli.command, cli::Command::Update { .. }))
        .then(update_notice::start)
        .flatten();
    let result = commands::dispatch(cli);
    if let Err(err) = &result {
        eprintln!("error: {}", prog::named(&format!("{err:#}")));
    }
    if let Some(notice) = notice {
        notice.finish();
    }
    if result.is_err() {
        std::process::exit(1);
    }
}
