//! A WordPress site's own platform words (tree docs/aoraki-wordpress-next-spec.md
//! §3.13, §9.5, §14, §3.7): `staging`, `rules`, `security`, `settings`,
//! `purge`. Each one is a console route; [`parse`] is pure so the words are
//! tested without a console.

use std::io::IsTerminal;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use super::many::ask_tty;
use super::target::App;
use crate::console::Console;

/// The words, in the order `help` lists them.
pub const WORDS: &[&str] = &["staging", "rules", "security", "settings", "purge"];

/// What to push (§3.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    All,
    Files,
    Database,
}

impl What {
    fn as_str(self) -> &'static str {
        match self {
            What::All => "all",
            What::Files => "files",
            What::Database => "database",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    StagingStatus,
    StagingCreate {
        package: Option<String>,
        domain: Option<String>,
    },
    StagingPush {
        what: Option<What>,
        delete_after: bool,
        confirm_changes: Option<u64>,
        remove: Vec<String>,
    },
    StagingRefresh,
    StagingPark,
    StagingUnpark,
    StagingDelete,
    RulesList,
    RulesAdd(Value),
    RulesImport {
        apply: bool,
    },
    RulesRm(String),
    SecurityList,
    SecuritySet(String, bool),
    SettingsShow,
    GateSet(bool),
    GateShow,
    GateRotate,
    /// The server, and whether lines nginx can't carry over are accepted
    /// (`--accept-untranslated`, after reading the report).
    WebServer(String, bool),
    Purge {
        urls: Vec<String>,
        cloudflare: bool,
    },
}

/// `--flag value` or `--flag=value`.
fn take(args: &mut Vec<String>, flag: &str) -> Result<Option<String>> {
    let eq = format!("{flag}=");
    if let Some(i) = args.iter().position(|a| a == flag) {
        if i + 1 >= args.len() {
            bail!("{flag} needs a value");
        }
        let v = args.remove(i + 1);
        args.remove(i);
        return Ok(Some(v));
    }
    if let Some(i) = args.iter().position(|a| a.starts_with(&eq)) {
        let v = args.remove(i)[eq.len()..].to_string();
        return Ok(Some(v));
    }
    Ok(None)
}

fn flag(args: &mut Vec<String>, f: &str) -> bool {
    match args.iter().position(|a| a == f) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    }
}

fn on_off(v: &str) -> Result<bool> {
    match v {
        "on" | "true" | "yes" => Ok(true),
        "off" | "false" | "no" => Ok(false),
        _ => bail!("say on or off, not {v:?}"),
    }
}

fn no_more(args: &[String], usage: &str) -> Result<()> {
    if let Some(a) = args.first() {
        bail!("unexpected {a:?}; usage: {usage}");
    }
    Ok(())
}

/// `word` and the words after it (aoraki's own flags already off the line;
/// `--yes`, `--quiet` and `--format=json` are dropped here, the caller has
/// them).
pub fn parse(word: &str, rest: &[String]) -> Result<Cmd> {
    let mut args: Vec<String> = rest
        .iter()
        .filter(|a| !matches!(a.as_str(), "--yes" | "--quiet" | "--format=json"))
        .cloned()
        .collect();
    let verb = if args.first().is_some_and(|a| !a.starts_with('-')) {
        Some(args.remove(0))
    } else {
        None
    };
    let cmd = match (word, verb.as_deref()) {
        ("staging", None | Some("status")) => Cmd::StagingStatus,
        ("staging", Some("create")) => {
            let package = take(&mut args, "--package")?;
            let domain = take(&mut args, "--domain")?;
            if let Some(m) = take(&mut args, "--media")? {
                if m != "copy" {
                    bail!("--media {m} comes later; staging copies production's media for now");
                }
            }
            Cmd::StagingCreate { package, domain }
        }
        ("staging", Some("push")) => {
            let files = flag(&mut args, "--files");
            let database = flag(&mut args, "--database");
            let what = match (files, database) {
                (true, true) => bail!("--files or --database, not both (neither pushes both)"),
                (true, false) => Some(What::Files),
                (false, true) => Some(What::Database),
                (false, false) => None,
            };
            let delete_after = flag(&mut args, "--delete-after");
            let confirm_changes = take(&mut args, "--confirm-changes")?
                .map(|n| {
                    n.parse::<u64>()
                        .context("--confirm-changes takes the number push shows")
                })
                .transpose()?;
            let mut remove = Vec::new();
            while let Some(r) = take(&mut args, "--remove")? {
                remove.push(r);
            }
            Cmd::StagingPush {
                what,
                delete_after,
                confirm_changes,
                remove,
            }
        }
        ("staging", Some("refresh")) => Cmd::StagingRefresh,
        ("staging", Some("park")) => Cmd::StagingPark,
        ("staging", Some("unpark")) => Cmd::StagingUnpark,
        ("staging", Some("delete")) => Cmd::StagingDelete,
        ("staging", Some(v)) => {
            bail!("staging {v}? it takes create, push, refresh, park, unpark, delete")
        }
        ("rules", None | Some("list")) => Cmd::RulesList,
        ("rules", Some("import")) => Cmd::RulesImport {
            apply: flag(&mut args, "--apply"),
        },
        ("rules", Some("rm")) => {
            if args.is_empty() {
                bail!("rules rm <rule-id> (`rules` lists the ids)");
            }
            Cmd::RulesRm(args.remove(0))
        }
        ("rules", Some("add")) => Cmd::RulesAdd(rule(&mut args)?),
        ("rules", Some(v)) => bail!("rules {v}? it takes add, rm, import"),
        ("security", None | Some("list")) => Cmd::SecurityList,
        ("security", Some("set")) => {
            if args.len() < 2 {
                bail!("security set <switch> on|off");
            }
            let key = args.remove(0);
            Cmd::SecuritySet(key, on_off(&args.remove(0))?)
        }
        ("security", Some(v)) => bail!("security {v}? it takes set <switch> on|off"),
        ("settings", None) => Cmd::SettingsShow,
        ("settings", Some("gate")) => {
            let v = if args.is_empty() {
                None
            } else {
                Some(args.remove(0))
            };
            match v.as_deref() {
                None | Some("show") => Cmd::GateShow,
                Some("rotate") => Cmd::GateRotate,
                Some(x) => Cmd::GateSet(on_off(x)?),
            }
        }
        ("settings", Some("web-server")) => {
            if args.is_empty() {
                bail!("settings web-server nginx|apache");
            }
            let accept = flag(&mut args, "--accept-untranslated");
            if args.is_empty() {
                bail!("settings web-server nginx|apache");
            }
            let to = args.remove(0);
            if !matches!(to.as_str(), "nginx" | "apache") {
                bail!("the web server is nginx or apache, not {to:?}");
            }
            Cmd::WebServer(to, accept)
        }
        ("settings", Some(v)) => {
            bail!("settings {v}? it takes gate on|off|show|rotate, web-server nginx|apache")
        }
        ("purge", v) => {
            let cloudflare = !flag(&mut args, "--no-cloudflare");
            let mut urls: Vec<String> = v.map(String::from).into_iter().collect();
            urls.append(&mut args);
            return Ok(Cmd::Purge { urls, cloudflare });
        }
        (w, _) => bail!("{w} isn't a site word"),
    };
    no_more(&args, &format!("aoraki @site {word} …"))?;
    Ok(cmd)
}

/// `rules add <kind> …` as the console's rule JSON (the server validates).
fn rule(args: &mut Vec<String>) -> Result<Value> {
    if args.is_empty() {
        bail!("rules add redirect|header|deny|expires …");
    }
    let kind = args.remove(0);
    let usage = match kind.as_str() {
        "redirect" => "rules add redirect <from> <to> [--code 301] [--prefix|--regex]",
        "header" => "rules add header <Name> <value> [--path /prefix/]",
        "deny" => "rules add deny <path> [--regex] [--except 1.2.3.4,…]",
        "expires" => "rules add expires images|css_js|fonts <days>",
        "basic_auth" | "password" => {
            bail!("password rules take passwords: add them on the console's Rules tab")
        }
        k => bail!("no rule kind {k:?}: redirect, header, deny or expires"),
    };
    let v = match kind.as_str() {
        "redirect" => {
            let code: u16 = take(args, "--code")?
                .map(|c| c.parse().context("--code is 301, 302, 307 or 308"))
                .transpose()?
                .unwrap_or(301);
            let t = if flag(args, "--regex") {
                "regex"
            } else if flag(args, "--prefix") {
                "prefix"
            } else {
                "exact"
            };
            if args.len() < 2 {
                bail!("{usage}");
            }
            let (from, to) = (args.remove(0), args.remove(0));
            json!({ "kind": "redirect", "from": { "type": t, "value": from }, "to": to, "code": code })
        }
        "header" => {
            let path = take(args, "--path")?;
            if args.len() < 2 {
                bail!("{usage}");
            }
            let (name, value) = (args.remove(0), args.remove(0));
            let mut v = json!({ "kind": "header", "name": name, "value": value });
            if let Some(p) = path {
                v["path_prefix"] = json!(p);
            }
            v
        }
        "deny" => {
            let regex = flag(args, "--regex");
            let except = take(args, "--except")?;
            if args.is_empty() {
                bail!("{usage}");
            }
            let at = args.remove(0);
            let mut v = match regex {
                true => json!({ "kind": "deny", "path_regex": at }),
                false => json!({ "kind": "deny", "path_prefix": at }),
            };
            if let Some(e) = except {
                v["except_ips"] = json!(e
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>());
            }
            v
        }
        "expires" => {
            if args.len() < 2 {
                bail!("{usage}");
            }
            let group = args.remove(0);
            let days: u32 = args
                .remove(0)
                .parse()
                .context("expires takes a number of days")?;
            json!({ "kind": "expires", "group": group, "seconds": days.saturating_mul(86400) })
        }
        _ => unreachable!(),
    };
    no_more(args, usage)?;
    Ok(v)
}

// ── running them ─────────────────────────────────────────────────────────

struct Site<'a> {
    console: &'a Console,
    id: String,
}

impl Site<'_> {
    fn url(&self, rest: &str) -> String {
        format!(
            "/orgs/{}/wordpress/sites/{}{rest}",
            self.console.org_hex, self.id
        )
    }
    fn get(&self, rest: &str) -> Result<Value> {
        Ok(self.console.get(&self.url(rest))?["data"].clone())
    }
    fn post(&self, rest: &str, body: Value) -> Result<Value> {
        Ok(self.console.post(&self.url(rest), &body)?["data"].clone())
    }
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

/// Ask unless `--yes`; with nobody to ask and no `--yes`, stop.
fn go_ahead(yes: bool, question: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    match ask_tty(question) {
        Some(a) if matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes") => Ok(()),
        Some(_) => bail!("nothing changed"),
        None => bail!("nothing changed: add --yes to run it without a question"),
    }
}

pub struct Flags {
    pub yes: bool,
    pub quiet: bool,
    pub json: bool,
}

pub fn run(console: &Console, app: &App, cmd: Cmd, f: &Flags) -> Result<i32> {
    let site = Site {
        console,
        id: app.id.clone(),
    };
    let print = |v: &Value| {
        if f.json {
            println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
        }
    };
    match cmd {
        Cmd::StagingStatus => {
            let d = site.get("")?;
            print(&d);
            if f.json {
                return Ok(0);
            }
            if s(&d, "role") == "staging" {
                println!(
                    "{} is the staging copy of {} ({})",
                    s(&d, "name"),
                    s(&d["production"], "name"),
                    s(&d["production"], "id")
                );
                println!("status: {}", s(&d, "status"));
            } else if d["staging"].is_object() {
                println!(
                    "staging: {} ({}), {}",
                    s(&d["staging"], "name"),
                    s(&d["staging"], "id"),
                    s(&d["staging"], "status")
                );
                println!("`aoraki @{}/staging …` runs a command there", app.name);
            } else {
                println!(
                    "{} has no staging copy; `aoraki @{} staging create` makes one",
                    s(&d, "name"),
                    app.name
                );
            }
            Ok(0)
        }
        Cmd::StagingCreate { package, domain } => {
            let package_id = match package {
                None => None,
                Some(p) => {
                    let list =
                        console.get(&format!("/orgs/{}/wordpress/packages", console.org_hex))?;
                    let hit = list["data"].as_array().into_iter().flatten().find(|k| {
                        s(k, "slug") == p
                            || s(k, "id") == p
                            || s(k, "name").eq_ignore_ascii_case(&p)
                    });
                    Some(s(hit.with_context(|| format!("no package {p:?}"))?, "id"))
                }
            };
            let mut body = json!({ "confirm_commerce": f.yes });
            if let Some(id) = package_id {
                body["package_id"] = json!(id);
            }
            if let Some(d) = domain {
                body["hostname"] = json!(d);
            }
            let d = match site.post("/staging", body) {
                Ok(d) => d,
                Err(e) if format!("{e:#}").contains("confirm_commerce") => {
                    bail!(
                        "{}",
                        format!("{e:#}").replace(
                            "Send confirm_commerce: true to go ahead.",
                            "Add --yes to go ahead."
                        )
                    )
                }
                Err(e) => return Err(e),
            };
            print(&d);
            if !f.json {
                println!(
                    "making {} ({}); it takes a few minutes",
                    s(&d, "name"),
                    s(&d, "id")
                );
                println!("`aoraki @{}/staging` once it's live", app.name);
            }
            Ok(0)
        }
        Cmd::StagingPush {
            what,
            delete_after,
            confirm_changes,
            remove,
        } => {
            let stg = staging_of(&site)?;
            let p = stg.get("/push-preview")?;
            let what = what.unwrap_or(if s(&p, "default_what") == "files" {
                What::Files
            } else {
                What::All
            });
            let changes = p["changes"].as_u64().unwrap_or(0);
            if !f.quiet {
                preview_text(&p, what);
            }
            let needs_count = what != What::Files && changes > 0;
            if needs_count {
                match confirm_changes {
                    Some(n) if n == changes => {}
                    Some(n) => bail!("production has {changes} changes since the copy now, not {n}; nothing pushed"),
                    None if f.yes || !std::io::stdin().is_terminal() => bail!(
                        "production has {changes} changes since the copy that a database push replaces; \
                         add --confirm-changes {changes} to push over them (or --files)"
                    ),
                    None => {
                        eprint!("type {changes} to replace those changes: ");
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        if line.trim() != changes.to_string() {
                            bail!("nothing pushed");
                        }
                    }
                }
            }
            go_ahead(f.yes, &format!("push {} to production?", what.as_str()))?;
            let mut body = json!({ "what": what.as_str(), "then": if delete_after { "delete" } else { "keep" }, "remove": remove });
            if what != What::Files {
                body["confirm_fingerprint"] = p["fingerprint"].clone();
                if changes > 0 {
                    body["confirm_changes"] = json!(changes);
                }
            }
            let push = stg.post("/push", body)?;
            let id = s(&push, "id");
            if !f.quiet {
                eprintln!("pushing ({id})…");
            }
            follow_push(&stg, &id, f)
        }
        Cmd::StagingRefresh => {
            let stg = staging_of(&site)?;
            go_ahead(f.yes, "copy production into staging again? staging's changes since the last copy are replaced (a backup of staging is taken first)")?;
            let d = stg.post("/refresh", json!({}))?;
            print(&d);
            if !f.json {
                println!(
                    "copying production again; `aoraki @{}/staging` shows when it's live",
                    app.name
                );
            }
            Ok(0)
        }
        Cmd::StagingPark | Cmd::StagingUnpark => {
            let stg = staging_of(&site)?;
            let park = matches!(cmd, Cmd::StagingPark);
            if park {
                go_ahead(
                    f.yes,
                    "turn staging off? it's backed up, its server closes and its billing stops",
                )?;
            }
            let d = stg.post(if park { "/park" } else { "/unpark" }, json!({}))?;
            print(&d);
            if !f.json {
                println!(
                    "{}",
                    if park {
                        "turning staging off"
                    } else {
                        "turning staging on"
                    }
                );
            }
            Ok(0)
        }
        Cmd::StagingDelete => {
            let stg = staging_of(&site)?;
            let d = stg.get("")?;
            let slug = s(&d, "slug");
            go_ahead(
                f.yes,
                &format!(
                    "delete the staging site {}? a final backup is kept",
                    s(&d, "name")
                ),
            )?;
            let v = console.delete(&stg.url(""), &json!({ "confirm": slug }))?;
            print(&v["data"]);
            if !f.json {
                println!("deleting {}", s(&d, "name"));
            }
            Ok(0)
        }
        Cmd::RulesList => {
            let d = site.get("/rules")?;
            print(&d);
            if f.json {
                return Ok(0);
            }
            println!("web server: {}", s(&d, "web_server"));
            for c in d["htaccess_changed"].as_array().into_iter().flatten() {
                println!(
                    "changed since the import: {} (`rules import` again)",
                    c.as_str().unwrap_or("")
                );
            }
            let rules = d["rules"].as_array().cloned().unwrap_or_default();
            if rules.is_empty() {
                println!("no rules");
            }
            for (i, r) in rules.iter().enumerate() {
                println!("{:>3}  {}  {}", i + 1, s(r, "id"), rule_line(&r["spec"]));
            }
            Ok(0)
        }
        Cmd::RulesAdd(rule) => {
            let d = site.post("/rules", rule)?;
            print(&d);
            if !f.json {
                println!("added; {} rules", d["rules"].as_array().map_or(0, Vec::len));
            }
            Ok(0)
        }
        Cmd::RulesRm(id) => {
            let v = console.delete(&site.url(&format!("/rules/{id}")), &json!({}))?;
            print(&v["data"]);
            if !f.json {
                println!("removed {id}");
            }
            Ok(0)
        }
        Cmd::RulesImport { apply } => {
            let report = if apply {
                site.post("/rules/import/apply", json!({}))?
            } else {
                site.post("/rules/import", json!({}))?
            };
            print(&report);
            if !f.json {
                let r = if apply { &report["report"] } else { &report };
                report_text(r);
                if apply {
                    println!(
                        "imported; {} rules now",
                        report["rules"].as_array().map_or(0, Vec::len)
                    );
                } else if r["translated"].as_array().is_some_and(|a| !a.is_empty()) {
                    println!("`rules import --apply` stores them");
                }
            }
            Ok(0)
        }
        Cmd::SecurityList => {
            let d = site.get("")?;
            print(&d["security"]);
            if !f.json {
                for (k, v) in d["security"].as_object().into_iter().flatten() {
                    println!(
                        "{k:<18} {}",
                        if v.as_bool() == Some(true) {
                            "on"
                        } else {
                            "off"
                        }
                    );
                }
            }
            Ok(0)
        }
        Cmd::SecuritySet(key, on) => {
            let d = settings(&site, json!({ "security": { key.clone(): on } }))?;
            print(&d["security"]);
            if !f.json {
                println!(
                    "{key} {}",
                    if d["security"][&key].as_bool() == Some(true) {
                        "on"
                    } else {
                        "off"
                    }
                );
            }
            Ok(0)
        }
        Cmd::SettingsShow => {
            let d = site.get("")?;
            let shown = json!({
                "php_version": d["php_version"], "web_server": d["web_server"],
                "password_gate": d["password_gate_enabled"], "mail_mode": d["mail_mode"],
                "cron_enabled": d["cron_enabled"], "outbound_allow": d["outbound_allow"],
                "page_cache": d["page_cache_enabled"], "redis": d["redis_enabled"],
            });
            print(&shown);
            if !f.json {
                for (k, v) in shown.as_object().into_iter().flatten() {
                    println!(
                        "{k:<15} {}",
                        match v {
                            Value::String(x) => x.clone(),
                            other => other.to_string(),
                        }
                    );
                }
            }
            Ok(0)
        }
        Cmd::GateSet(on) => {
            let d = settings(&site, json!({ "password_gate": on }))?;
            if !f.json {
                println!(
                    "password gate {}",
                    if d["password_gate_enabled"].as_bool() == Some(true) {
                        "on"
                    } else {
                        "off"
                    }
                );
                if on {
                    println!(
                        "`aoraki @{} settings gate show` prints the user and password",
                        app.name
                    );
                }
            } else {
                print(&json!({ "enabled": d["password_gate_enabled"] }));
            }
            Ok(0)
        }
        Cmd::GateShow | Cmd::GateRotate => {
            let g = if matches!(cmd, Cmd::GateRotate) {
                site.post("/password-gate/rotate", json!({}))?
            } else {
                site.get("/password-gate")?
            };
            print(&g);
            if !f.json {
                println!(
                    "gate:     {}",
                    if g["enabled"].as_bool() == Some(true) {
                        "on"
                    } else {
                        "off"
                    }
                );
                if let Some(u) = g["user"].as_str() {
                    println!("user:     {u}");
                    println!("password: {}", s(&g, "password"));
                }
            }
            Ok(0)
        }
        Cmd::WebServer(to, accept) => {
            if to == "nginx" {
                let r = site.post("/rules/import", json!({}))?;
                if !f.quiet {
                    report_text(&r);
                }
                // Lines that would stop working are never dropped on --yes
                // alone: the flag says the report was read.
                let lost = r["not_translated"].as_array().map_or(0, Vec::len);
                if lost > 0 && !accept {
                    bail!(
                        "{lost} .htaccess line(s) can't be carried to nginx and would stop working; \
                         read them above, then run it again with --accept-untranslated"
                    );
                }
            }
            go_ahead(f.yes, &format!("switch the site to {to}? it's checked after, and goes back by itself if the check fails"))?;
            let r = site.post(
                "/web-server",
                json!({ "web_server": to, "accept_untranslated": accept }),
            )?;
            print(&r);
            if r["switched"].as_bool() == Some(true) {
                if !f.json {
                    println!("the site runs on {}", s(&r, "web_server"));
                }
                Ok(0)
            } else {
                let failed: Vec<String> = r["smoke"]["checks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| c["ok"].as_bool() != Some(true))
                    .map(|c| s(c, "name"))
                    .collect();
                bail!(
                    "the check after the switch failed ({}); the site went back to {}",
                    failed.join(", "),
                    s(&r, "web_server")
                )
            }
        }
        Cmd::Purge { urls, cloudflare } => {
            let mut body = json!({ "cloudflare": cloudflare });
            if !urls.is_empty() {
                body["paths"] = json!(urls);
            }
            let r = site.post("/cache/purge", body)?;
            print(&r);
            if !f.json && !f.quiet {
                println!(
                    "{}",
                    if urls.is_empty() {
                        "purged the page cache"
                    } else {
                        "purged those pages"
                    }
                );
                if let Some(cf) = r["cloudflare"].as_object() {
                    println!(
                        "cloudflare: {}",
                        cf.get("status").and_then(Value::as_str).unwrap_or("done")
                    );
                }
            }
            Ok(0)
        }
    }
}

/// PUT /settings with only what changes (the server keeps the rest).
fn settings(site: &Site, patch: Value) -> Result<Value> {
    Ok(site.console.put(&site.url("/settings"), &patch)?["data"].clone())
}

/// The staging site: this one if it is staging, else production's.
fn staging_of<'a>(site: &Site<'a>) -> Result<Site<'a>> {
    let d = site.get("")?;
    if s(&d, "role") == "staging" {
        return Ok(Site {
            console: site.console,
            id: site.id.clone(),
        });
    }
    let id = d["staging"]["id"].as_str().with_context(|| {
        format!(
            "{} has no staging copy; `staging create` makes one",
            s(&d, "name")
        )
    })?;
    Ok(Site {
        console: site.console,
        id: id.to_string(),
    })
}

/// The push screen (§3.9) as text.
fn preview_text(p: &Value, what: What) {
    let changes = p["changes"].as_u64().unwrap_or(0);
    if p["commerce"].as_bool() == Some(true) {
        eprintln!("production is a shop: a database push replaces its orders and customers since the copy");
    }
    if what != What::Files {
        if changes == 0 {
            eprintln!("production's database hasn't changed since the copy");
        } else {
            let d = &p["fingerprint_diff"];
            eprintln!(
                "production has at least {changes} changes since the copy ({} new orders, {} new users, {} new comments)",
                d["new_orders"], d["new_users"], d["new_comments"]
            );
        }
    }
    if what != What::Database {
        for pl in p["plugins"].as_array().into_iter().flatten() {
            let (st, pr) = (pl["staging"].as_str(), pl["production"].as_str());
            if st == pr {
                continue;
            }
            let note = if pl["downgrade"].as_bool() == Some(true) {
                "  goes back to staging's older version"
            } else if pl["production_only"].as_bool() == Some(true) {
                "  only on production: kept (--remove plugins/<folder> removes it)"
            } else {
                ""
            };
            eprintln!(
                "  {}  {} → {}{note}",
                s(pl, "slug"),
                pr.unwrap_or("—"),
                st.unwrap_or("—")
            );
        }
    }
    eprintln!(
        "production is in maintenance for about {} min",
        p["estimate_minutes"].as_u64().unwrap_or(5)
    );
}

/// Wait for the push to end, printing each new step.
fn follow_push(stg: &Site, id: &str, f: &Flags) -> Result<i32> {
    let start = Instant::now();
    let mut last = String::new();
    let mut misses = 0;
    loop {
        // A dropped request isn't a failed push: it runs on in aoraki.
        let list = match stg.get("/pushes") {
            Ok(l) => {
                misses = 0;
                l
            }
            Err(e) if misses < 5 => {
                misses += 1;
                if !f.quiet {
                    eprintln!("  (couldn't ask aoraki: {e:#}; trying again)");
                }
                std::thread::sleep(Duration::from_secs(10));
                continue;
            }
            Err(e) => bail!(
                "lost touch with aoraki ({e:#}); the push carries on — the console's Staging tab, \
                 or `aok @site staging status`, shows how it ends"
            ),
        };
        let p = list
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| s(p, "id") == id)
            .cloned()
            .context("the push is gone from the list")?;
        let status = s(&p, "status");
        let step = s(&p, "step");
        if !f.quiet && step != last && !step.is_empty() {
            eprintln!("  {step}");
            last = step;
        }
        match status.as_str() {
            "completed" => {
                if !f.quiet {
                    println!("pushed to production");
                }
                return Ok(0);
            }
            "failed" | "rolled_back" | "rollback_failed" => {
                bail!("push {status}: {}", s(&p, "error"));
            }
            _ => {}
        }
        if start.elapsed() > Duration::from_secs(3 * 3600) {
            bail!("still pushing after 3 hours; the console's Staging tab shows it");
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn rule_line(spec: &Value) -> String {
    match spec["kind"].as_str().unwrap_or("") {
        "redirect" => format!(
            "redirect {} {} → {}",
            s(&spec["from"], "type"),
            s(&spec["from"], "value"),
            format_args!("{} {}", spec["code"], s(spec, "to"))
        ),
        "header" => format!(
            "header {}: {}{}",
            s(spec, "name"),
            s(spec, "value"),
            spec["path_prefix"]
                .as_str()
                .map(|p| format!(" (under {p})"))
                .unwrap_or_default()
        ),
        "deny" => format!(
            "deny {}{}",
            spec["path_prefix"]
                .as_str()
                .or(spec["path_regex"].as_str())
                .unwrap_or(""),
            spec["except_ips"]
                .as_array()
                .filter(|a| !a.is_empty())
                .map(|a| format!(
                    " except {}",
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                ))
                .unwrap_or_default()
        ),
        "expires" => format!(
            "expires {} {}d",
            s(spec, "group"),
            spec["seconds"].as_u64().unwrap_or(0) / 86400
        ),
        "basic_auth" => format!(
            "password {} ({} users)",
            s(spec, "path_prefix"),
            spec["users"].as_array().map_or(0, Vec::len)
        ),
        k => k.to_string(),
    }
}

fn report_text(r: &Value) {
    let lines = |k: &str| r[k].as_array().cloned().unwrap_or_default();
    let at = |l: &Value| format!("{}:{}", s(l, "file"), l["line"]);
    for t in lines("translated") {
        println!("  brought over  {}  ({})", rule_line(&t["rule"]), at(&t));
    }
    for p in lines("php") {
        println!(
            "  php setting   {} = {}  ({})",
            s(&p, "key"),
            p["value"],
            at(&p)
        );
    }
    for l in lines("not_translated") {
        println!(
            "  NOT brought   {}  ({}: {})",
            s(&l, "text"),
            at(&l),
            s(&l, "reason")
        );
    }
    if lines("files").is_empty() {
        println!("  the site has no .htaccess files");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(word: &str, line: &str) -> Result<Cmd> {
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        parse(word, &args)
    }

    #[test]
    fn staging_words() {
        assert_eq!(p("staging", "").unwrap(), Cmd::StagingStatus);
        assert_eq!(
            p(
                "staging",
                "create --package mini --domain stage.shop.com --yes"
            )
            .unwrap(),
            Cmd::StagingCreate {
                package: Some("mini".into()),
                domain: Some("stage.shop.com".into())
            }
        );
        assert!(p("staging", "create --media parent").is_err());
        assert_eq!(
            p(
                "staging",
                "push --database --confirm-changes 17 --delete-after"
            )
            .unwrap(),
            Cmd::StagingPush {
                what: Some(What::Database),
                delete_after: true,
                confirm_changes: Some(17),
                remove: vec![]
            }
        );
        assert_eq!(
            p(
                "staging",
                "push --files --remove plugins/a --remove=plugins/b"
            )
            .unwrap(),
            Cmd::StagingPush {
                what: Some(What::Files),
                delete_after: false,
                confirm_changes: None,
                remove: vec!["plugins/a".into(), "plugins/b".into()]
            }
        );
        assert!(p("staging", "push --files --database").is_err());
        assert!(p("staging", "push --confirm-changes lots").is_err());
        assert_eq!(p("staging", "park").unwrap(), Cmd::StagingPark);
        assert!(p("staging", "frobnicate").is_err());
        assert!(p("staging", "park extra").is_err());
    }

    #[test]
    fn rules_words_build_the_consoles_json() {
        assert_eq!(p("rules", "").unwrap(), Cmd::RulesList);
        assert_eq!(
            p("rules", "add redirect /old /new --code 302").unwrap(),
            Cmd::RulesAdd(
                json!({ "kind": "redirect", "from": { "type": "exact", "value": "/old" }, "to": "/new", "code": 302 })
            )
        );
        assert_eq!(
            p("rules", "add redirect ^/blog/(.*)$ /news/$1 --regex").unwrap(),
            Cmd::RulesAdd(
                json!({ "kind": "redirect", "from": { "type": "regex", "value": "^/blog/(.*)$" }, "to": "/news/$1", "code": 301 })
            )
        );
        assert_eq!(
            p("rules", "add deny /private/ --except 1.2.3.4,5.6.7.8").unwrap(),
            Cmd::RulesAdd(
                json!({ "kind": "deny", "path_prefix": "/private/", "except_ips": ["1.2.3.4", "5.6.7.8"] })
            )
        );
        assert_eq!(
            p("rules", "add expires images 30").unwrap(),
            Cmd::RulesAdd(json!({ "kind": "expires", "group": "images", "seconds": 2592000 }))
        );
        assert_eq!(
            p(
                "rules",
                "add header X-Frame-Options SAMEORIGIN --path /app/"
            )
            .unwrap(),
            Cmd::RulesAdd(
                json!({ "kind": "header", "name": "X-Frame-Options", "value": "SAMEORIGIN", "path_prefix": "/app/" })
            )
        );
        assert!(p("rules", "add basic_auth /x").is_err());
        assert!(p("rules", "add redirect /only-one").is_err());
        assert_eq!(
            p("rules", "import --apply").unwrap(),
            Cmd::RulesImport { apply: true }
        );
        assert_eq!(
            p("rules", "rm wsr_abc").unwrap(),
            Cmd::RulesRm("wsr_abc".into())
        );
        assert!(p("rules", "rm").is_err());
    }

    #[test]
    fn security_settings_and_purge() {
        assert_eq!(
            p("security", "set xmlrpc on").unwrap(),
            Cmd::SecuritySet("xmlrpc".into(), true)
        );
        assert!(p("security", "set xmlrpc maybe").is_err());
        assert_eq!(p("settings", "gate off").unwrap(), Cmd::GateSet(false));
        assert_eq!(p("settings", "gate").unwrap(), Cmd::GateShow);
        assert_eq!(p("settings", "gate rotate").unwrap(), Cmd::GateRotate);
        assert_eq!(
            p("settings", "web-server nginx").unwrap(),
            Cmd::WebServer("nginx".into(), false)
        );
        assert_eq!(
            p("settings", "web-server --accept-untranslated nginx").unwrap(),
            Cmd::WebServer("nginx".into(), true)
        );
        assert!(p("settings", "web-server litespeed").is_err());
        assert_eq!(
            p("purge", "").unwrap(),
            Cmd::Purge {
                urls: vec![],
                cloudflare: true
            }
        );
        assert_eq!(
            p("purge", "/shop/ https://x.com/a --no-cloudflare").unwrap(),
            Cmd::Purge {
                urls: vec!["/shop/".into(), "https://x.com/a".into()],
                cloudflare: false
            }
        );
    }
}
