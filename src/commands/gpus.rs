//! `aoraki gpus` — list Aoraki GPUs available to deploy on
//! (`aoraki launch --gpu`). Provider-neutral: model, VRAM, price,
//! availability — the console handles where they physically run.

use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::console::Console;

pub fn run(remote: Option<String>) -> Result<()> {
    let console = Console::connect(remote.as_deref())?;

    let resp = console.get(&format!("/orgs/{}/gpu-catalog", console.org_hex))?;
    let gpus = resp["data"].as_array().cloned().unwrap_or_default();
    if gpus.is_empty() {
        println!("no GPUs in the catalog yet — availability refreshes every ~15 minutes");
        return Ok(());
    }

    println!("{:<28} {:>6} {:>9} {:>7}", "GPU", "VRAM", "$/hr", "avail");
    println!("{}", "─".repeat(54));
    for g in &gpus {
        let name = g["name"].as_str().unwrap_or("?");
        let vram = g["vram_gb"]
            .as_i64()
            .map(|v| format!("{v}G"))
            .unwrap_or_else(|| "—".into());
        let rate = g["hourly_rate_usd"]
            .as_f64()
            .map(|r| format!("{r:.2}"))
            .unwrap_or_else(|| "—".into());
        let avail = g["available_count"].as_i64().unwrap_or(0);
        let usable = avail > 0 && g["is_available"].as_bool().unwrap_or(false);
        let dim = if usable { "" } else { "\x1b[2m" };
        let reset = if usable { "" } else { "\x1b[0m" };
        println!("{dim}{name:<28} {vram:>6} {rate:>9} {avail:>7}{reset}");
    }
    println!("\ndeploy: aoraki launch --image IMG --port PORT --gpu \"MODEL\"   (or bare --gpu for cheapest available)");
    println!(
        "billing runs per-hour for the whole time a GPU deployment exists — un-deploy when done"
    );
    Ok(())
}

pub struct LogsOpts {
    pub follow: bool,
    /// Lines to show first. None: 200, or every line since `--since`.
    pub lines: Option<u32>,
    pub since: Option<String>,
    pub timestamps: bool,
}

/// Least time between follow reads (the console asks for at most one read
/// per second, and polling every 2 s is plenty for a terminal).
const FOLLOW_EVERY: Duration = Duration::from_secs(2);
/// Gap between reads while the console says more is ready.
const DRAIN_GAP: Duration = Duration::from_secs(1);
/// Follow gives up after this many failed reads in a row.
const MAX_FAILURES: u32 = 5;

/// `aoraki gpu-logs <id> [-f] [-n N] [--since 30m] [-t]` — container logs
/// for a GPU deployment. The console pages them (`?tail=` / `?since_ms=` /
/// `?cursor=`); a console without paged logs answers `{ logs: <text> }`,
/// printed as is.
pub fn logs(id: String, opts: LogsOpts, remote: Option<String>) -> Result<()> {
    let since_ms = match opts.since.as_deref() {
        Some(s) => {
            let ago = parse_since(s).ok_or_else(|| {
                anyhow!("--since takes a number and a unit, e.g. 90s, 30m, 2h, 1d")
            })?;
            Some((chrono::Utc::now().timestamp_millis() as u64).saturating_sub(ago))
        }
        None => None,
    };
    let console = Console::connect(remote.as_deref())?;
    let base = format!("/orgs/{}/gpu-deploys/{}/logs", console.org_hex, id);
    let first_url = first_page_url(&base, opts.lines, since_ms);

    let data = console.get(&first_url)?["data"].clone();
    if data.get("lines").is_none() {
        // Console from before paged logs.
        match data["logs"].as_str() {
            Some(logs) if !logs.is_empty() => println!("{logs}"),
            _ => println!("no logs available yet — the workload may still be starting"),
        }
        if opts.follow {
            eprintln!("this console can't follow GPU logs yet — showing what it has");
        }
        return Ok(());
    }

    let printed = print_page(&data, opts.timestamps);
    if !opts.follow {
        if printed == 0 {
            println!("no logs available yet — the workload may still be starting");
        }
        return Ok(());
    }

    let mut page = data;
    let mut waiting_noted = false;
    let mut failures = 0;
    loop {
        let wait = match next_step(&page) {
            Step::Stop => {
                let status = page["status"].as_str().unwrap_or("ended");
                eprintln!("── deployment {status} — end of logs ──");
                return Ok(());
            }
            Step::Read { wait } => wait,
        };
        if page["cursor"].is_null() && !waiting_noted {
            eprintln!("── waiting for the machine to start… ──");
            waiting_noted = true;
        }
        std::thread::sleep(wait);
        let url = match page["cursor"].as_str() {
            Some(c) => format!("{base}?cursor={}", url_encode(c)),
            // No machine yet: ask for the first page again.
            None => first_url.clone(),
        };
        match console.get(&url) {
            Ok(resp) => {
                failures = 0;
                page = resp["data"].clone();
                print_page(&page, opts.timestamps);
            }
            Err(e) => {
                failures += 1;
                if failures >= MAX_FAILURES {
                    return Err(e.context("following GPU logs"));
                }
                eprintln!("── couldn't read logs ({e}); trying again ──");
                std::thread::sleep(FOLLOW_EVERY * failures);
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Stop,
    Read { wait: Duration },
}

/// What a follow does after `page`: stop once the console says the
/// deployment has ended; otherwise read again after the console's wait,
/// a short gap while more is ready, or the usual poll interval.
fn next_step(page: &Value) -> Step {
    if page["ended"].as_bool() == Some(true) {
        return Step::Stop;
    }
    let wait = match page["retry_after_ms"].as_u64() {
        Some(ms) => Duration::from_millis(ms).max(DRAIN_GAP),
        None if page["has_more"].as_bool() == Some(true) => DRAIN_GAP,
        None => FOLLOW_EVERY,
    };
    Step::Read { wait }
}

/// `tail` only when asked for (the console defaults to 200, or to every
/// line since `since_ms`); the console caps it.
fn first_page_url(base: &str, lines: Option<u32>, since_ms: Option<u64>) -> String {
    let mut q = Vec::new();
    if let Some(n) = lines {
        q.push(format!("tail={n}"));
    }
    if let Some(ms) = since_ms {
        q.push(format!("since_ms={ms}"));
    }
    if q.is_empty() {
        q.push("tail=200".into());
    }
    format!("{base}?{}", q.join("&"))
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Print a page's lines (stderr lines to stderr); returns how many.
fn print_page(page: &Value, timestamps: bool) -> usize {
    if page["reset"].as_bool() == Some(true) {
        eprintln!("── log position reset — showing the latest lines ──");
    }
    if page["new_run"].as_bool() == Some(true) {
        eprintln!("── placed on a new machine ──");
    }
    let lines = page["lines"].as_array().cloned().unwrap_or_default();
    for l in &lines {
        let text = format_line(l, timestamps);
        if l["stream"].as_str() == Some("stderr") {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
    }
    lines.len()
}

fn format_line(l: &Value, timestamps: bool) -> String {
    let msg = l["message"].as_str().unwrap_or("");
    if !timestamps {
        return msg.to_string();
    }
    let ts = l["timestamp_ms"]
        .as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| " ".repeat(19));
    format!("{ts}  {msg}")
}

/// `90s`, `30m`, `2h`, `1d` → milliseconds.
fn parse_since(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = num.parse().ok()?;
    let per = match unit {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    n.checked_mul(per)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn since_takes_seconds_to_days() {
        assert_eq!(parse_since("90s"), Some(90_000));
        assert_eq!(parse_since("30m"), Some(1_800_000));
        assert_eq!(parse_since("2h"), Some(7_200_000));
        assert_eq!(parse_since("1d"), Some(86_400_000));
        assert_eq!(parse_since("2"), None);
        assert_eq!(parse_since("h"), None);
        assert_eq!(parse_since("5w"), None);
        assert_eq!(parse_since("-5m"), None);
    }

    #[test]
    fn first_page_sends_tail_only_when_asked() {
        assert_eq!(first_page_url("/l", None, None), "/l?tail=200");
        assert_eq!(first_page_url("/l", Some(50), None), "/l?tail=50");
        // --since alone: every line since, not capped at 200.
        assert_eq!(first_page_url("/l", None, Some(7)), "/l?since_ms=7");
        assert_eq!(
            first_page_url("/l", Some(5), Some(7)),
            "/l?tail=5&since_ms=7"
        );
    }

    #[test]
    fn cursors_are_url_encoded() {
        assert_eq!(url_encode("eyJy.abc-_~"), "eyJy.abc-_~");
        assert_eq!(url_encode("a+b/c=&d"), "a%2Bb%2Fc%3D%26d");
    }

    #[test]
    fn lines_print_with_utc_times_when_asked() {
        let l = json!({ "message": "hashrate 1.2 GH/s", "stream": "stdout", "timestamp_ms": 1_793_750_400_000u64 });
        assert_eq!(format_line(&l, false), "hashrate 1.2 GH/s");
        assert_eq!(
            format_line(&l, true),
            "2026-11-04 00:00:00  hashrate 1.2 GH/s"
        );
        let old = json!({ "message": "x", "stream": "stdout", "timestamp_ms": null });
        assert_eq!(format_line(&old, true), format!("{}  x", " ".repeat(19)));
    }

    #[test]
    fn follow_stops_only_when_the_console_says_it_ended() {
        assert_eq!(
            next_step(&json!({ "ended": true, "cursor": null })),
            Step::Stop
        );
        // A finished run on a live deployment: a new machine may follow.
        assert_eq!(
            next_step(&json!({ "ended": false, "complete": true, "cursor": "c" })),
            Step::Read { wait: FOLLOW_EVERY }
        );
        // No machine yet (no cursor): keep asking, don't give up.
        assert_eq!(
            next_step(&json!({ "ended": false, "cursor": null, "retry_after_ms": 3000 })),
            Step::Read {
                wait: Duration::from_millis(3000)
            }
        );
    }

    #[test]
    fn follow_waits_as_told_and_never_hammers() {
        assert_eq!(
            next_step(&json!({ "has_more": true, "cursor": "c" })),
            Step::Read { wait: DRAIN_GAP }
        );
        assert_eq!(
            next_step(&json!({ "retry_after_ms": 10, "cursor": "c" })),
            Step::Read { wait: DRAIN_GAP }
        );
        assert_eq!(
            next_step(&json!({ "retry_after_ms": 20000, "has_more": true })),
            Step::Read {
                wait: Duration::from_secs(20)
            }
        );
    }

    #[test]
    fn stderr_lines_and_markers_are_counted_like_any_line() {
        let page = json!({
            "new_run": true,
            "lines": [
                { "message": "out", "stream": "stdout", "timestamp_ms": 1 },
                { "message": "err", "stream": "stderr", "timestamp_ms": 2 }
            ]
        });
        assert_eq!(print_page(&page, false), 2);
        assert_eq!(print_page(&json!({ "lines": [] }), false), 0);
    }
}
