//! Dispatch (WP-CLI spec §3.1, §4.1, §4.2): which words go to clap's
//! commands as before, and what the rest mean. Pure: no config, no network.

use super::words;

/// An `aoraki` command line that isn't one of clap's commands: a target
/// (`@shop`), `wp` first, or a word aoraki doesn't own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Invocation {
    /// `aoraki wp …`: always WP-CLI (the escape hatch, §3.1).
    pub wp_first: bool,
    /// `@shop` without the `@`, when the first word (after `wp`) was one.
    pub target: Option<String>,
    /// The words after the target, aoraki-only flags removed.
    pub words: Vec<String>,
    pub remote: Option<String>,
    pub no_backup: bool,
    /// `--no-stdin`: don't read stdin (`while read s; do aoraki @$s …; done
    /// < sites.txt` needs it, as `ssh -n` does).
    pub no_stdin: bool,
    /// `--yes` (also passed on to WP-CLI).
    pub yes: bool,
    /// `--quiet` (also passed on): aoraki's own notes go too.
    pub quiet: bool,
    /// `--format=json` (also passed on): `@all` prints one JSON array.
    pub json: bool,
}

/// None: clap's commands handle the line, unchanged (`aoraki deploy`,
/// `aoraki logs staging`, `aoraki --version`, a bare `aoraki config`).
pub fn invocation(args: &[String], clap_words: &[&str]) -> Option<Invocation> {
    let first = args.first()?;
    let wp_first = first == "wp";
    let rest = if wp_first { &args[1..] } else { args };
    let target = rest
        .first()
        .and_then(|w| w.strip_prefix('@'))
        .map(String::from);
    if !wp_first
        && target.is_none()
        && (first.starts_with('-') || clap_words.contains(&first.as_str()))
    {
        return None;
    }
    let mut inv = Invocation {
        wp_first,
        target: target.clone(),
        ..Default::default()
    };
    let mut after = &rest[usize::from(target.is_some())..];
    // `aoraki @shop wp plugin list`: `wp` after the target means the same
    // as before it (the spec's `aok @shop/staging wp plugin list`, §3.13).
    if !wp_first && target.is_some() && after.first().is_some_and(|w| w == "wp") {
        inv.wp_first = true;
        after = &after[1..];
    }
    let mut words = after.iter();
    let mut passthrough = false;
    while let Some(w) = words.next() {
        if passthrough {
            inv.words.push(w.clone());
            continue;
        }
        match w.as_str() {
            "--" => {
                passthrough = true;
                inv.words.push(w.clone());
            }
            "--remote" => inv.remote = words.next().cloned(),
            "--no-backup" => inv.no_backup = true,
            "--no-stdin" => inv.no_stdin = true,
            _ if w.starts_with("--remote=") => {
                inv.remote = Some(w["--remote=".len()..].to_string())
            }
            _ => {
                match w.as_str() {
                    "--yes" => inv.yes = true,
                    "--quiet" => inv.quiet = true,
                    "--format=json" => inv.json = true,
                    _ => {}
                }
                inv.words.push(w.clone());
            }
        }
    }
    Some(inv)
}

/// What the words do on the resolved target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `aoraki @shop` alone.
    Status,
    /// `aoraki @shop terminal`: bash in a PTY.
    Terminal,
    /// `aoraki @shop db adminer`: a one-time sign-in link to the site's
    /// database manager (aoraki's verb on the shared `db`; WP-CLI has no
    /// `db adminer`).
    DbAdminer,
    /// A WordPress site's own word (`staging`, `rules`, `security`,
    /// `settings`, `purge`): a console route ([`super::site`]).
    Site(String),
    /// One of clap's commands, with the target as its environment.
    Platform(String),
    /// WP-CLI. `interactive`: it needs a PTY (§5.3), so it runs on the
    /// terminal channel with the argv instead of the runner.
    Wp {
        argv: Vec<String>,
        interactive: bool,
    },
    /// A WP-CLI word on an app that isn't WordPress.
    NotWordPress { word: String },
    /// A shared word on an app whose stack doesn't have it yet (§7).
    NotYet { word: String },
    /// Neither side's word.
    Unknown {
        word: String,
        suggestion: Option<String>,
    },
}

/// The word after `db` (flags skipped): `adminer` in `db adminer`.
fn db_verb(words: &[String]) -> Option<&str> {
    let mut rest = words.iter().filter(|w| !w.starts_with('-'));
    rest.next()?;
    rest.next().map(String::as_str)
}

/// Spec §3.1, steps 2–5 (step 1, the target, is resolved by then).
pub fn action(inv: &Invocation, wordpress: bool, platform: &[&str]) -> Action {
    let wp = |argv: &[String]| Action::Wp {
        argv: argv.to_vec(),
        interactive: interactive(argv),
    };
    if inv.wp_first {
        return if wordpress {
            wp(&inv.words)
        } else {
            Action::NotWordPress {
                word: inv.words.first().cloned().unwrap_or_else(|| "wp".into()),
            }
        };
    }
    // The first word that isn't a flag (`--url=… plugin list`).
    let Some(word) = inv.words.iter().find(|w| !w.starts_with('-')).cloned() else {
        return match wordpress && !inv.words.is_empty() {
            true => wp(&inv.words),
            false => Action::Status,
        };
    };
    if word == "terminal" {
        return Action::Terminal;
    }
    if wordpress && super::site::WORDS.contains(&word.as_str()) {
        return Action::Site(word);
    }
    let ours = platform.contains(&word.as_str()) || words::NEW_PLATFORM.contains(&word.as_str());
    if ours && !words::SHARED.contains(&word.as_str()) {
        return Action::Platform(word);
    }
    if word == "db" && wordpress && db_verb(&inv.words) == Some("adminer") {
        return Action::DbAdminer;
    }
    if words::SHARED.contains(&word.as_str()) {
        return match wordpress {
            true => wp(&inv.words),
            false => Action::NotYet { word },
        };
    }
    // Not aoraki's: WP-CLI's on a WordPress site, unless it's closest to
    // one of aoraki's words (and isn't WP-CLI's): a typo of `status` must
    // not reach WP-CLI. Elsewhere, the closest word of either side.
    if words::is_wp_word(&word) {
        return match wordpress {
            true => wp(&inv.words),
            false => Action::NotWordPress { word },
        };
    }
    let ours: Vec<&str> = platform
        .iter()
        .copied()
        .chain(words::NEW_PLATFORM.iter().copied())
        .collect();
    let mut both = ours.clone();
    for w in words::wp_top_level() {
        both.push(w);
    }
    let nearest = words::closest(&word, both);
    match (wordpress, nearest) {
        (true, Some(s)) if ours.contains(&s) => Action::Unknown {
            word,
            suggestion: Some(s.to_string()),
        },
        (true, _) => wp(&inv.words),
        (false, s) => Action::Unknown {
            word,
            suggestion: s.map(String::from),
        },
    }
}

/// The positional words (flags dropped).
fn positional(argv: &[String]) -> Vec<&str> {
    argv.iter()
        .filter(|a| !a.starts_with("--"))
        .map(String::as_str)
        .collect()
}

/// Needs a PTY (§5.3). The server holds the same rule
/// (wordpress-agent-protocol `classify`); this one only picks the channel.
pub fn interactive(argv: &[String]) -> bool {
    if argv
        .iter()
        .any(|a| a == "--prompt" || a.starts_with("--prompt="))
    {
        return true;
    }
    matches!(positional(argv)[..], ["shell", ..] | ["db", "cli", ..])
}

/// A command the server backs up first (§5.1). aoraki decides the backup;
/// this copy only decides whether `@all` asks before running (§4.1) and
/// whether the target is named first. Kept in step with the server's
/// list (tree: crates/wordpress-agent-protocol/src/cli.rs).
pub fn destructive(argv: &[String]) -> bool {
    let has = |f: &str| {
        argv.iter()
            .any(|a| a == f || a.starts_with(&format!("{f}=")))
    };
    let pos = positional(argv);
    let w = |i: usize| pos.get(i).copied().unwrap_or("");
    matches!(
        (w(0), w(1)),
        ("db", "import" | "reset" | "clean")
            | ("import", _)
            | ("site", "empty" | "delete")
            | ("core", "update-db" | "update")
            | ("post" | "user" | "option" | "comment" | "term", "delete")
            | ("plugin", "delete" | "uninstall" | "update")
            | ("theme", "delete" | "update")
    ) || (w(0) == "search-replace" && !has("--dry-run") && !has("--export"))
        || (matches!(w(0), "plugin" | "theme") && w(1) == "install" && has("--force"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAP: &[&str] = &[
        "login", "logout", "rename", "whoami", "update", "default", "link", "connect", "deploy",
        "launch", "gpus", "gpu-logs", "logs", "deploys", "status", "run", "restart", "open",
        "doctor", "config", "help",
    ];

    fn inv(line: &str) -> Option<Invocation> {
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        invocation(&args, CLAP)
    }

    fn act(line: &str, wordpress: bool) -> Action {
        action(&inv(line).expect("not clap"), wordpress, CLAP)
    }

    #[test]
    fn a_sites_own_words_are_aorakis_on_wordpress() {
        for w in super::super::site::WORDS {
            assert_eq!(
                act(&format!("@shop {w}"), true),
                Action::Site(w.to_string())
            );
            assert!(!words::is_wp_word(w), "{w} is a WP-CLI word");
        }
        assert_eq!(
            act("@shop staging push --files", true),
            Action::Site("staging".into())
        );
        // `wp` first is always WP-CLI's.
        assert_eq!(act("wp @shop rules", true), wp("rules"));
        // And after the target (`aok @shop/staging wp plugin list`, §3.13).
        assert_eq!(act("@shop wp plugin list", true), wp("plugin list"));
        // Elsewhere they're platform words not built yet.
        assert_eq!(
            act("@api staging", false),
            Action::Platform("staging".into())
        );
    }

    #[test]
    fn db_adminer_is_aorakis_and_every_other_db_is_wp_clis() {
        assert_eq!(act("@shop db adminer", true), Action::DbAdminer);
        assert_eq!(act("wp @shop db adminer", true), wp("db adminer"));
        assert_eq!(act("@shop db export -", true), wp("db export -"));
        assert_eq!(act("@shop db query", true), wp("db query"));
        assert_eq!(
            act("@api db adminer", false),
            Action::NotYet { word: "db".into() }
        );
    }

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn wp(s: &str) -> Action {
        Action::Wp {
            argv: argv(s),
            interactive: false,
        }
    }

    /// §3.1 and §4.1, row by row.
    #[test]
    fn dispatch_table() {
        // clap's commands are unchanged.
        for line in [
            "",
            "deploy",
            "logs staging -f",
            "config",
            "config staging",
            "--version",
            "-h",
            "help",
            "login --url https://x",
        ] {
            assert_eq!(inv(line), None, "{line:?} stays clap's");
        }
        // 1. `@target` first; `aoraki @shop` alone is status.
        assert_eq!(act("@shop", true), Action::Status);
        assert_eq!(act("@staging", false), Action::Status);
        // 2. `wp` first: WP-CLI, always, even for aoraki's words.
        assert_eq!(act("wp @shop status", true), wp("status"));
        assert_eq!(act("wp plugin list", true), wp("plugin list"));
        assert_eq!(
            act("wp @shop logs", false),
            Action::NotWordPress {
                word: "logs".into()
            }
        );
        // 3. Platform words.
        assert_eq!(act("@shop terminal", true), Action::Terminal);
        assert_eq!(
            act("@staging logs -f", false),
            Action::Platform("logs".into())
        );
        assert_eq!(act("@shop status", true), Action::Platform("status".into()));
        // §8's words are aoraki's before they're built: never WP-CLI's.
        assert_eq!(
            act("@shop backup restore bkp_1", true),
            Action::Platform("backup".into())
        );
        assert_eq!(act("apps", true), Action::Platform("apps".into()));
        // 4. Shared words: WP-CLI on WordPress, not yet elsewhere.
        assert_eq!(
            act("@shop config get DB_NAME", true),
            wp("config get DB_NAME")
        );
        assert_eq!(act("@shop cache flush", true), wp("cache flush"));
        assert_eq!(act("@shop help plugin", true), wp("help plugin"));
        assert_eq!(
            act("@api config list", false),
            Action::NotYet {
                word: "config".into()
            }
        );
        // `shell` and `db cli` need a PTY.
        assert_eq!(
            act("@shop shell", true),
            Action::Wp {
                argv: argv("shell"),
                interactive: true
            }
        );
        assert_eq!(
            act("@shop db cli", true),
            Action::Wp {
                argv: argv("db cli"),
                interactive: true
            }
        );
        // 5. Anything else: WP-CLI on WordPress (with or without `@`) …
        assert_eq!(act("@shop plugin list", true), wp("plugin list"));
        assert_eq!(act("plugin list", true), wp("plugin list"));
        assert_eq!(
            act("@shop some-package-word x", true),
            wp("some-package-word x")
        );
        // … elsewhere: no plugins here.
        assert_eq!(
            act("@api plugin list", false),
            Action::NotWordPress {
                word: "plugin".into()
            }
        );
        // A typo of aoraki's word never reaches WP-CLI.
        assert_eq!(
            act("@shop stauts", true),
            Action::Unknown {
                word: "stauts".into(),
                suggestion: Some("status".into())
            }
        );
        assert_eq!(
            act("@api plugn list", false),
            Action::Unknown {
                word: "plugn".into(),
                suggestion: Some("plugin".into())
            }
        );
        // Flags before the command word.
        assert_eq!(
            act("@shop --url=a.com post list", true),
            wp("--url=a.com post list")
        );
    }

    #[test]
    fn a_handle_after_the_first_word_stays_an_argument() {
        let i = inv("@shop option update twitter @handle").unwrap();
        assert_eq!(i.target.as_deref(), Some("shop"));
        assert_eq!(i.words, argv("option update twitter @handle"));
        let i = inv("option update twitter @handle").unwrap();
        assert_eq!(i.target, None);
        assert_eq!(i.words, argv("option update twitter @handle"));
        let i = inv("wp @shop option get @x").unwrap();
        assert_eq!(i.target.as_deref(), Some("shop"));
        assert_eq!(i.words, argv("option get @x"));
    }

    #[test]
    fn aoraki_flags_are_taken_and_shared_ones_passed_on() {
        let i = inv(
            "@all plugin delete hello --remote testnet --no-backup --no-stdin --yes --format=json",
        )
        .unwrap();
        assert_eq!(i.remote.as_deref(), Some("testnet"));
        assert!(i.no_backup && i.no_stdin && i.yes && i.json);
        assert_eq!(i.words, argv("plugin delete hello --yes --format=json"));
        let i = inv("@shop --remote=prod --quiet plugin list").unwrap();
        assert_eq!(i.remote.as_deref(), Some("prod"));
        assert!(i.quiet);
        assert_eq!(i.words, argv("--quiet plugin list"));
        // After `--` nothing is aoraki's.
        let i = inv("@shop eval-file x.php -- --remote y").unwrap();
        assert_eq!(i.remote, None);
        assert_eq!(i.words, argv("eval-file x.php -- --remote y"));
    }

    #[test]
    fn the_cli_list_of_destructive_commands() {
        for s in [
            "db import -",
            "db reset --yes",
            "search-replace a b",
            "import x.xml",
            "site empty --yes",
            "post delete 1",
            "option delete x",
            "plugin delete hello",
            "plugin uninstall hello",
            "plugin update --all",
            "core update",
            "core update-db",
            "theme install x --force",
        ] {
            assert!(destructive(&argv(s)), "{s}");
        }
        for s in [
            "plugin list",
            "db export -",
            "search-replace a b --dry-run",
            "plugin install x",
            "option get siteurl",
        ] {
            assert!(!destructive(&argv(s)), "{s}");
        }
    }
}
