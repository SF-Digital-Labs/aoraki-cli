//! aoraki speaks WP-CLI (tree docs/aoraki-cli-wp-commands-spec.md):
//! `aoraki @shop plugin list` == `aoraki wp @shop plugin list` == `wp plugin
//! list` on the site. Lines that start with one of clap's commands go to
//! them unchanged; everything else is dispatched here (§3.1).

pub mod exec;
pub mod many;
pub mod route;
pub mod site;
pub mod socket;
pub mod target;
pub mod terminal;
pub mod words;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser};
use serde_json::Value;

use crate::config;
use crate::console::Console;
use route::{Action, Invocation};
use target::{App, OrgApps};

/// clap's command names (and `help`): lines starting with one are clap's.
pub fn clap_words() -> Vec<String> {
    let mut out: Vec<String> = crate::cli::Cli::command()
        .get_subcommands()
        .flat_map(|c| {
            std::iter::once(c.get_name().to_string()).chain(c.get_all_aliases().map(String::from))
        })
        .collect();
    out.push("help".into());
    out
}

/// None: not ours, clap parses the line.
pub fn invocation(args: &[String]) -> Option<Invocation> {
    let owned = clap_words();
    let clap: Vec<&str> = owned.iter().map(String::as_str).collect();
    route::invocation(args, &clap)
}

/// Run it; the exit code.
pub fn execute(inv: &Invocation) -> i32 {
    let owned = clap_words();
    let clap: Vec<&str> = owned.iter().map(String::as_str).collect();
    match run(inv, &clap) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {}", crate::prog::named(&format!("{e:#}")));
            1
        }
    }
}

static CANCEL: AtomicBool = AtomicBool::new(false);
static PRESSES: AtomicUsize = AtomicUsize::new(0);

/// Ctrl-C cancels the command (it's killed on the site); a second one
/// leaves at once and the command may run on.
fn on_ctrl_c() {
    let _ = ctrlc::set_handler(|| {
        if PRESSES.fetch_add(1, Ordering::SeqCst) > 0 {
            eprintln!("\nleft; the command may still be running on the site");
            std::process::exit(exec::CANCELLED);
        }
        CANCEL.store(true, Ordering::SeqCst);
    });
}

fn run(inv: &Invocation, clap: &[&str]) -> Result<i32> {
    // A typo of aoraki's own word is caught before any lookup (whatever
    // the app, it can't be a WP-CLI word).
    if let unknown @ Action::Unknown { .. } = route::action(inv, true, clap) {
        let none = App {
            id: String::new(),
            name: String::new(),
            wordpress: true,
            kind: "WordPress".into(),
            status: String::new(),
            client: None,
            url: None,
        };
        return not_here(&none, &unknown);
    }
    // `@shop/staging`: the site's staging copy (next spec §3.13, §85 Q17).
    if let Some((base, rest)) = inv.target.as_deref().and_then(staging_target) {
        if rest != "staging" {
            bail!("@{base}/{rest}? the one site path is @{base}/staging");
        }
        let console = Console::connect(inv.remote.as_deref())?;
        let apps = find(&console, Some(base))?;
        let [prod] = &apps[..] else {
            bail!("@{base} names {} sites; /staging takes one", apps.len());
        };
        if !prod.wordpress {
            bail!(
                "{} is a {} app; only WordPress sites have staging",
                shown(prod),
                prod.kind
            );
        }
        let d = console.get(&format!(
            "/orgs/{}/wordpress/sites/{}",
            console.org_hex, prod.id
        ))?;
        let stg = &d["data"]["staging"];
        let id = stg["id"].as_str().with_context(|| {
            format!(
                "{} has no staging copy; `aoraki @{base} staging create` makes one",
                shown(prod)
            )
        })?;
        let app = App {
            id: id.to_string(),
            name: stg["name"].as_str().unwrap_or(id).to_string(),
            wordpress: true,
            kind: "WordPress".into(),
            status: stg["status"].as_str().unwrap_or("").to_string(),
            client: prod.client.clone(),
            url: None,
        };
        return one(inv, clap, &console, &app);
    }
    // A name of this repo's aoraki.toml environments first (§4.1): the
    // positional environments of today keep working as `@staging`.
    if let Some(t) = inv.target.as_deref().filter(|t| is_name(t)) {
        if let Ok((_, repo)) = config::find_repo_config() {
            // Exactly its name or one of its aliases (no prefixes here: a
            // site called `prod` must stay reachable from the repo).
            let env = repo
                .environments
                .iter()
                .find(|(name, e)| *name == t || e.aliases.iter().any(|a| a == t))
                .map(|(name, _)| name.clone());
            if let Some(env) = env {
                let cfg = &repo.environments[&env];
                return repo_env(
                    inv,
                    clap,
                    &env,
                    cfg.deployment.clone(),
                    cfg.server.is_some(),
                    cfg.remote.clone(),
                );
            }
        }
    }
    let console = Console::connect(inv.remote.as_deref())?;
    let apps = find(&console, inv.target.as_deref())?;
    if apps.len() > 1
        || matches!(inv.target.as_deref(), Some(t) if t == "all" || t.starts_with("client:"))
    {
        return across(inv, clap, &console, apps);
    }
    one(inv, clap, &console, &apps[0])
}

/// `shop/staging` → (`shop`, `staging`). `/` never appears in a slug, a
/// hex id or a hostname, so it can't be part of a site's own name.
fn staging_target(t: &str) -> Option<(&str, &str)> {
    t.split_once('/')
        .filter(|(base, _)| !base.is_empty() && *base != "all" && !base.starts_with("client:"))
}

/// A name, not an id or a group.
fn is_name(t: &str) -> bool {
    !(t == "all"
        || t.starts_with("client:")
        || t.starts_with("wst_")
        || t.starts_with("dpl_")
        || t.starts_with("gpu_"))
}

fn find(console: &Console, target: Option<&str>) -> Result<Vec<App>> {
    // A site id needs no lookup: it is WordPress, and the console answers
    // for its access itself.
    if let Some(id) = target.filter(|t| t.starts_with("wst_")) {
        return Ok(vec![App {
            id: id.to_string(),
            name: id.to_string(),
            wordpress: true,
            kind: "WordPress".into(),
            status: "live".into(),
            client: None,
            url: None,
        }]);
    }
    let org = &console.org_hex;
    // A member without WordPress access (or a console without it) just
    // has no sites.
    let sites = console
        .get(&format!("/orgs/{org}/wordpress/sites"))
        .map(|v| v["data"].clone())
        .unwrap_or(Value::Null);
    let deployments = console
        .get(&format!("/orgs/{org}/deployments"))
        .context("listing the org's deployments")?;
    OrgApps::from_json(&sites, &deployments["data"]).find(target, &console.org_name)
}

fn shown(app: &App) -> String {
    match app.id == app.name {
        true => app.id.clone(),
        false => app.name.clone(),
    }
}

fn not_here(app: &App, action: &Action) -> Result<i32> {
    match action {
        Action::NotWordPress { word } => bail!(
            "{} is a {} app; `{word}` is a WordPress command",
            shown(app),
            app.kind
        ),
        Action::NotYet { word } => bail!(
            "`{word}` on {} apps isn't built yet (on WordPress sites it's WP-CLI's)",
            app.kind
        ),
        Action::Unknown { word, suggestion } => match suggestion {
            Some(s) => bail!("unknown command '{word}'; did you mean `{s}`?"),
            None => bail!("unknown command '{word}' (`aoraki help` lists aoraki's)"),
        },
        _ => bail!("not available here"),
    }
}

fn path(console: &Console, app: &App, socket: &str) -> String {
    console.ws_url(&format!(
        "/orgs/{}/deployments/{}/{socket}",
        console.org_hex, app.id
    ))
}

fn columns() -> Option<u16> {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse().ok())
        .or_else(|| terminal::size().map(|s| s.0))
}

fn one(inv: &Invocation, clap: &[&str], console: &Console, app: &App) -> Result<i32> {
    let label = format!("@{}", shown(app));
    match route::action(inv, app.wordpress, clap) {
        Action::Status => {
            println!(
                "{} ({}) in {}: {}, {}",
                app.name, app.id, console.org_name, app.kind, app.status
            );
            if let Some(u) = &app.url {
                println!("{u}");
            }
            Ok(0)
        }
        Action::Terminal if app.kind == "GPU" => {
            bail!(
                "GPU deploys have no terminal; `aoraki gpu-logs {}` shows their logs",
                app.id
            )
        }
        Action::Terminal => terminal::run(&path(console, app, "terminal"), console.token(), None),
        Action::DbAdminer => {
            let v = console.post(
                &format!(
                    "/orgs/{}/wordpress/sites/{}/database/adminer",
                    console.org_hex, app.id
                ),
                &serde_json::json!({}),
            )?;
            let link = &v["data"];
            let url = link["url"].as_str().context("the console sent no link")?;
            println!("{url}");
            if !inv.quiet {
                eprintln!(
                    "a one-time sign-in to {}'s database manager (Adminer); it works once{}",
                    shown(app),
                    link["expires_at"]
                        .as_str()
                        .map(|t| format!(", until {t}"))
                        .unwrap_or_default()
                );
            }
            Ok(0)
        }
        Action::Site(word) => {
            let at = inv.words.iter().position(|w| *w == word).unwrap_or(0);
            let cmd = site::parse(&word, &inv.words[at + 1..])?;
            site::run(
                console,
                app,
                cmd,
                &site::Flags {
                    yes: inv.yes,
                    quiet: inv.quiet,
                    json: inv.json,
                },
            )
        }
        Action::Platform(word) => bail!(
            "`aoraki {label} {word}` isn't in this CLI yet for cloud apps; the console has it"
        ),
        Action::Wp {
            argv,
            interactive: true,
        } => terminal::run(
            &path(console, app, "terminal"),
            console.token(),
            Some(&argv),
        ),
        Action::Wp {
            argv,
            interactive: false,
        } => {
            if route::destructive(&argv) && !inv.quiet {
                eprintln!("{} ({}) in {}", app.name, app.id, console.org_name);
            }
            on_ctrl_c();
            let req = exec::Request {
                url: path(console, app, "exec"),
                token: console.token().to_string(),
                argv,
                no_backup: inv.no_backup,
                columns: columns(),
                target: label,
            };
            Ok(exec::run(
                &req,
                exec::stdin_for_run(inv.no_stdin),
                &mut exec::Live { quiet: inv.quiet },
                &CANCEL,
            ))
        }
        other => not_here(app, &other),
    }
}

fn across(inv: &Invocation, clap: &[&str], console: &Console, apps: Vec<App>) -> Result<i32> {
    let group = inv.target.as_deref().unwrap_or("all");
    let (live, idle): (Vec<App>, Vec<App>) = apps.into_iter().partition(|a| a.status == "live");
    let argv = match route::action(inv, true, clap) {
        Action::Status => {
            for a in live.iter().chain(idle.iter()) {
                println!("{}\t{}\t{}", a.id, a.name, a.status);
            }
            return Ok(0);
        }
        Action::Wp {
            interactive: true, ..
        } => {
            bail!("that needs a terminal: run it on one site (`aoraki @<site> …`)")
        }
        Action::Wp { argv, .. } => argv,
        Action::Terminal | Action::Platform(_) | Action::DbAdminer | Action::Site(_) => {
            bail!("@{group} runs WP-CLI commands; other words take one app")
        }
        other => {
            return not_here(
                &live
                    .first()
                    .or(idle.first())
                    .cloned()
                    .unwrap_or_else(|| App {
                        id: group.into(),
                        name: group.into(),
                        wordpress: true,
                        kind: "WordPress".into(),
                        status: String::new(),
                        client: None,
                        url: None,
                    }),
                &other,
            )
        }
    };
    if !idle.is_empty() && !inv.quiet {
        let names: Vec<String> = idle
            .iter()
            .map(|a| format!("{} ({})", a.name, a.status))
            .collect();
        eprintln!(
            "skipping {} that aren't live: {}",
            idle.len(),
            names.join(", ")
        );
    }
    if live.is_empty() {
        bail!("no live sites in @{group}");
    }
    let question = format!(
        "Run `{}` on {} sites in {}?",
        argv.join(" "),
        live.len(),
        console.org_name
    );
    if let Err(why) = many::confirmed(route::destructive(&argv), inv.yes, &question, many::ask_tty)
    {
        bail!("{why}");
    }
    let argv = many::with_yes(&argv);
    on_ctrl_c();
    let mut failed = 0usize;
    let mut entries = Vec::new();
    let token = console.token().to_string();
    many::run_all(
        &live,
        |a| exec::Request {
            url: path(console, a, "exec"),
            token: token.clone(),
            argv: argv.clone(),
            no_backup: inv.no_backup,
            columns: columns(),
            target: format!("@{}", a.name),
        },
        &CANCEL,
        |r| {
            if r.code != 0 {
                failed += 1;
            }
            match inv.json {
                true => entries.push(many::json_entry(&r)),
                false => many::print_text(&r),
            }
        },
    );
    if inv.json {
        println!("{}", Value::Array(entries));
    }
    if failed > 0 && !inv.quiet && !inv.json {
        eprintln!("{failed} of {} sites failed", live.len());
    }
    if CANCEL.load(Ordering::SeqCst) {
        return Ok(exec::CANCELLED);
    }
    Ok(i32::from(failed > 0))
}

/// `@staging …` for an environment of this repo's aoraki.toml.
fn repo_env(
    inv: &Invocation,
    clap: &[&str],
    env: &str,
    deployment: Option<String>,
    box_env: bool,
    env_remote: Option<String>,
) -> Result<i32> {
    let cloud = |what: &str| -> Result<(Console, App)> {
        if box_env {
            bail!("{env} runs on a server of yours, not in the Aoraki cloud: {what}");
        }
        let id = deployment
            .clone()
            .with_context(|| format!("{env} has no deployment yet: `aoraki deploy {env}` first"))?;
        let console = Console::connect(inv.remote.as_deref().or(env_remote.as_deref()))?;
        let app = find(&console, Some(&id))?.remove(0);
        Ok((console, app))
    };
    match route::action(inv, false, clap) {
        Action::Status => clap_run(&["status", env]),
        Action::Platform(word) if !clap.contains(&word.as_str()) => {
            bail!("`{word}` isn't in this CLI yet; the console has it")
        }
        Action::Platform(word) => {
            let at = inv.words.iter().position(|w| *w == word).unwrap_or(0);
            let mut args: Vec<&str> = vec![word.as_str(), env];
            args.extend(inv.words.iter().skip(at + 1).map(String::as_str));
            clap_run(&args)
        }
        Action::Terminal => {
            let (console, app) = cloud(&format!("`aoraki run {env} -- bash` opens a shell there"))?;
            terminal::run(&path(&console, &app, "terminal"), console.token(), None)
        }
        Action::NotYet { word } if word == "config" && (box_env || deployment.is_none()) => {
            bail!("`config` here is coming; `aoraki config {env}` lists its keys today")
        }
        // A WordPress lease pinned in aoraki.toml is rare; ask the console.
        Action::NotWordPress { .. } | Action::Wp { .. } | Action::NotYet { .. }
            if !box_env && deployment.is_some() =>
        {
            let (console, app) = cloud("")?;
            if app.wordpress {
                return one(inv, clap, &console, &app);
            }
            not_here(&app, &route::action(inv, false, clap))
        }
        other => not_here(
            &App {
                id: env.into(),
                name: env.into(),
                wordpress: false,
                kind: if box_env { "server" } else { "container" }.into(),
                status: String::new(),
                client: None,
                url: None,
            },
            &other,
        ),
    }
}

/// Hand a rewritten line to clap's commands (`@staging logs -f` →
/// `logs staging -f`).
fn clap_run(args: &[&str]) -> Result<i32> {
    let cli = crate::cli::Cli::try_parse_from(
        std::iter::once(crate::prog::prog()).chain(args.iter().copied()),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    crate::commands::dispatch(cli)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_staging_target_is_the_site_then_its_path() {
        assert_eq!(staging_target("shop/staging"), Some(("shop", "staging")));
        assert_eq!(
            staging_target("wst_abc/staging"),
            Some(("wst_abc", "staging"))
        );
        assert_eq!(staging_target("shop"), None);
        assert_eq!(staging_target("all/staging"), None);
        assert_eq!(staging_target("client:acme/staging"), None);
        assert_eq!(staging_target("/staging"), None);
    }
}
