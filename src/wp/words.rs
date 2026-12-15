//! The words on both sides of the line (WP-CLI spec §3, §10).
//!
//! WP-CLI's list is generated, never kept by hand: `wp cli cmd-dump` from
//! the phar the wordpress-site image pins (tree:
//! apps/aoraki/images/wordpress-site/Dockerfile, `WP_CLI_VERSION`). When the
//! image bumps it, regenerate `wp-cli-<version>.txt` (one command path per
//! line, `global --flag` for WP-CLI's globals), point [`WP_CLI`] at it, and
//! run the tests: the guard test names any word that now collides.

/// The WP-CLI version the list came from.
#[cfg(test)]
pub const WP_CLI_VERSION: &str = "2.12.0";
const WP_CLI: &str = include_str!("wp-cli-2.12.0.txt");

/// Shared words (§3): WP-CLI's meaning on a WordPress site; on other
/// stacks aoraki implements the same verbs as each stack arrives (§7).
pub const SHARED: &[&str] = &["db", "config", "cache", "cron", "shell", "help"];

/// Platform words this CLI adds for apps in the cloud (§8). The existing
/// commands (`login`, `deploy`, `logs`, …) are platform words too; they
/// come from the clap definition ([`crate::cli::Cli`]).
/// Reserved now, built in phase 3, so none of them changes meaning later
/// (a WP-CLI package's `backup` would otherwise answer until then).
pub const NEW_PLATFORM: &[&str] = &[
    "terminal", "apps", "delete", "settings", "backup", "domain", "plan", "migrate", "licence",
    // A WordPress site's own words (next spec §3.13, §9.5, §14, S2.5).
    "staging", "rules", "security", "purge",
];

/// aoraki's own flags (§4.2), and whether each also goes on to WP-CLI
/// (`--yes` and `--quiet` mean the same on both sides). `route` takes them
/// off the line; this list is what the guard test checks.
#[cfg(test)]
pub const AORAKI_FLAGS: &[(&str, bool)] = &[
    ("--remote", false),
    ("--no-backup", false),
    ("--no-stdin", false),
    ("--yes", true),
    ("--quiet", true),
];

fn lines() -> impl Iterator<Item = &'static str> {
    WP_CLI
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

/// WP-CLI's top-level words (`plugin`, `db`, `search-replace`, …).
pub fn wp_top_level() -> impl Iterator<Item = &'static str> {
    lines().filter(|l| !l.starts_with("global ") && !l.contains(' '))
}

pub fn is_wp_word(word: &str) -> bool {
    wp_top_level().any(|w| w == word)
}

/// WP-CLI's global flags (`--path`, `--url`, …).
#[cfg(test)]
pub fn wp_globals() -> impl Iterator<Item = &'static str> {
    lines().filter_map(|l| l.strip_prefix("global "))
}

/// Every command path (`plugin list`, `db export`, …).
#[cfg(test)]
pub fn wp_commands() -> impl Iterator<Item = &'static str> {
    lines().filter(|l| !l.starts_with("global "))
}

/// Edit distance, for "did you mean".
pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != *cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The closest of `words` to `word`, if it's a likely typo.
pub fn closest<'a>(word: &str, words: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = if word.chars().count() <= 4 { 1 } else { 2 };
    words
        .into_iter()
        .map(|w| (distance(word, w), w))
        .filter(|(d, _)| *d > 0 && *d <= limit)
        .min_by_key(|(d, _)| *d)
        .map(|(_, w)| w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn platform_words() -> Vec<String> {
        let cli = crate::cli::Cli::command();
        let mut out: Vec<String> = Vec::new();
        for c in cli.get_subcommands() {
            out.push(c.get_name().to_string());
            out.extend(c.get_all_aliases().map(String::from));
        }
        out.extend(NEW_PLATFORM.iter().map(|s| s.to_string()));
        out
    }

    /// Spec §10: no platform word (or alias of one) is a WP-CLI top-level
    /// word, except the shared ones, which mean WP-CLI's thing.
    #[test]
    fn guard_platform_words_are_never_wp_cli_words() {
        let clashes: Vec<String> = platform_words()
            .into_iter()
            .filter(|w| is_wp_word(w) && !SHARED.contains(&w.as_str()))
            .collect();
        assert!(
            clashes.is_empty(),
            "WP-CLI {WP_CLI_VERSION} also has {clashes:?}: rename aoraki's word (spec §4) \
             or make it shared (§3)"
        );
    }

    /// Spec §10: every shared word is a WP-CLI word (so it means WP-CLI's
    /// thing on a WordPress site and nothing else).
    #[test]
    fn guard_shared_words_are_wp_cli_words() {
        for w in SHARED {
            assert!(is_wp_word(w), "{w} is no longer a WP-CLI word");
        }
    }

    /// Spec §4.2: aoraki's own flags are never WP-CLI globals, except the
    /// ones that mean the same and pass through.
    #[test]
    fn guard_aoraki_flags_are_not_wp_cli_globals() {
        for (flag, passes_through) in AORAKI_FLAGS {
            let global = wp_globals().any(|g| g == *flag);
            assert!(
                !global || *passes_through,
                "{flag} is a WP-CLI {WP_CLI_VERSION} global: aoraki can't take it"
            );
        }
        // And the globals the spec names are all in the list (a wrong or
        // truncated dump would make the guard pass vacuously).
        for g in [
            "--path",
            "--url",
            "--user",
            "--ssh",
            "--http",
            "--skip-plugins",
            "--skip-themes",
            "--skip-packages",
            "--require",
            "--exec",
            "--context",
            "--color",
            "--no-color",
            "--debug",
            "--prompt",
            "--quiet",
        ] {
            assert!(wp_globals().any(|x| x == g), "{g} missing from the dump");
        }
    }

    #[test]
    fn the_dump_is_whole() {
        assert!(wp_top_level().count() >= 40);
        assert!(wp_commands().any(|c| c == "plugin list"));
        assert!(wp_commands().any(|c| c == "search-replace"));
        assert!(wp_commands().any(|c| c == "db export"));
    }

    #[test]
    fn typos_find_the_word() {
        assert_eq!(closest("stauts", ["status", "logs"]), Some("status"));
        assert_eq!(
            closest("lgos", ["status", "logs"]),
            None,
            "short words allow one edit"
        );
        assert_eq!(closest("log", ["status", "logs"]), Some("logs"));
        assert_eq!(closest("plugin", ["status", "logs"]), None);
    }
}
