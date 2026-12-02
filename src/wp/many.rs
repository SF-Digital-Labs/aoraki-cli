//! `@all` and `@client:…` (WP-CLI spec §4.1): up to 4 sites at a time, each
//! site's output whole under an `@<name>` header (as WP-CLI's `@all`
//! prints), non-zero if any failed, one JSON array with `--format=json`,
//! and a question before a destructive command unless `--yes`.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::Mutex;

use serde_json::json;

use super::exec::{self, Captured, Out, Request};
use super::target::App;

pub const AT_ONCE: usize = 4;

/// Whether to go ahead. `ask` puts the question to a person and returns
/// their answer; None when nobody's there to ask (stdin isn't a terminal).
pub fn confirmed(
    destructive: bool,
    yes: bool,
    question: &str,
    ask: impl FnOnce(&str) -> Option<String>,
) -> Result<(), String> {
    if !destructive || yes {
        return Ok(());
    }
    match ask(question) {
        Some(a) if matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes") => Ok(()),
        Some(_) => Err("nothing ran".into()),
        None => Err("nothing ran: add --yes to run it on several sites without a question".into()),
    }
}

/// Ask on the terminal; None if stdin isn't one.
pub fn ask_tty(question: &str) -> Option<String> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return None;
    }
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok()?;
    Some(line)
}

/// WP-CLI's own "Are you sure?" for these reads stdin, which `@all` doesn't
/// send: once the person has said yes to aoraki's question, `--yes` goes
/// on so the answer isn't an empty "no" that exits 0 having done nothing.
pub fn with_yes(argv: &[String]) -> Vec<String> {
    let pos: Vec<&str> = argv
        .iter()
        .filter(|a| !a.starts_with("--"))
        .map(String::as_str)
        .collect();
    let asks = matches!(
        pos[..],
        ["db", "reset" | "clean", ..]
            | ["site", "empty" | "delete", ..]
            | ["config", "shuffle-salts", ..]
    );
    let mut out = argv.to_vec();
    if asks && !argv.iter().any(|a| a == "--yes") {
        out.push("--yes".into());
    }
    out
}

pub struct Result1 {
    pub app: App,
    pub code: i32,
    pub out: Captured,
}

/// Run `make(app)` on every app, `AT_ONCE` at a time, and hand each
/// result to `done` in the apps' order as soon as it and those before it
/// are in.
pub fn run_all(
    apps: &[App],
    make: impl Fn(&App) -> Request + Sync,
    cancel: &AtomicBool,
    mut done: impl FnMut(Result1),
) {
    let next = Mutex::new(0usize);
    let (tx, rx) = mpsc::channel::<(usize, Result1)>();
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(apps.len()) {
            let tx = tx.clone();
            let (next, make) = (&next, &make);
            scope.spawn(move || loop {
                let i = {
                    let mut n = next.lock().unwrap();
                    let i = *n;
                    *n += 1;
                    i
                };
                let Some(app) = apps.get(i) else { return };
                let mut out = Captured::default();
                // After Ctrl-C no site starts (an Update All, once queued,
                // can't be stopped).
                let code = if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    out.note("not run (cancelled)");
                    exec::CANCELLED
                } else {
                    exec::run(&make(app), None, &mut out, cancel)
                };
                let r = Result1 {
                    app: app.clone(),
                    code,
                    out,
                };
                if tx.send((i, r)).is_err() {
                    return;
                }
            });
        }
        drop(tx);
        let mut waiting: BTreeMap<usize, Result1> = BTreeMap::new();
        let mut want = 0;
        for (i, r) in rx {
            waiting.insert(i, r);
            while let Some(r) = waiting.remove(&want) {
                done(r);
                want += 1;
            }
        }
    });
}

/// Print one site's result the way WP-CLI's `@all` does.
pub fn print_text(r: &Result1) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "@{}", r.app.name);
    let _ = o.write_all(&r.out.stdout);
    let _ = o.flush();
    let mut e = std::io::stderr().lock();
    let _ = e.write_all(&r.out.stderr);
}

pub fn json_entry(r: &Result1) -> serde_json::Value {
    json!({
        "target": format!("@{}", r.app.name),
        "id": r.app.id,
        "exit_code": r.code,
        "stdout": String::from_utf8_lossy(&r.out.stdout),
        "stderr": String::from_utf8_lossy(&r.out.stderr),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmed_run_answers_wp_clis_own_question() {
        let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert_eq!(with_yes(&v("db reset")), v("db reset --yes"));
        assert_eq!(
            with_yes(&v("site empty --uploads")),
            v("site empty --uploads --yes")
        );
        assert_eq!(with_yes(&v("db reset --yes")), v("db reset --yes"));
        // Commands without the flag would reject it.
        assert_eq!(
            with_yes(&v("plugin delete hello")),
            v("plugin delete hello")
        );
    }

    /// After Ctrl-C no further site starts (nothing even connects).
    #[test]
    fn after_ctrl_c_no_site_starts() {
        let apps: Vec<App> = (1..=3)
            .map(|n| App {
                id: n.to_string(),
                name: format!("s{n}"),
                wordpress: true,
                kind: "WordPress".into(),
                status: "live".into(),
                client: None,
                url: None,
            })
            .collect();
        let mut codes = Vec::new();
        run_all(
            &apps,
            |_| panic!("no request is made"),
            &AtomicBool::new(true),
            |r| codes.push(r.code),
        );
        assert_eq!(codes, [exec::CANCELLED; 3]);
    }

    #[test]
    fn destructive_commands_ask_unless_yes() {
        let never = |_: &str| -> Option<String> { panic!("asked") };
        assert!(
            confirmed(false, false, "q", never).is_ok(),
            "reads never ask"
        );
        assert!(
            confirmed(true, true, "q", never).is_ok(),
            "--yes doesn't ask"
        );
        assert!(confirmed(true, false, "q", |_| Some("y\n".into())).is_ok());
        assert!(confirmed(true, false, "q", |_| Some("YES\n".into())).is_ok());
        assert!(
            confirmed(true, false, "q", |_| Some("\n".into())).is_err(),
            "default no"
        );
        let err = confirmed(true, false, "q", |_| None).unwrap_err();
        assert!(err.contains("--yes"), "no terminal: says how: {err}");
    }

    #[test]
    fn results_come_out_in_order_and_failures_count() {
        use std::net::TcpListener;
        use tungstenite::Message;
        // One fake console answering every site: the site in the URL path
        // decides the exit code and how long it takes.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("ws://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut path = String::new();
                    let cb =
                        |r: &tungstenite::handshake::server::Request,
                         resp: tungstenite::handshake::server::Response| {
                            path = r.uri().path().to_string();
                            Ok(resp)
                        };
                    let mut ws = tungstenite::accept_hdr(s, cb).unwrap();
                    let n: u64 = path.trim_start_matches('/').parse().unwrap();
                    let _ = ws.read();
                    let _ = ws.read();
                    std::thread::sleep(std::time::Duration::from_millis(50 * (6 - n)));
                    let out = base64::Engine::encode(
                        &base64::engine::general_purpose::STANDARD,
                        format!("site {n}\n"),
                    );
                    for f in [
                        json!({ "type": "Started", "payload": { "exec_id": "x" } }),
                        json!({ "type": "Stdout", "payload": { "data": out } }),
                        json!({ "type": "Exit", "payload": { "code": i32::from(n == 3), "reason": "exited" } }),
                    ] {
                        let _ = ws.send(Message::Text(f.to_string()));
                    }
                    let _ = ws.read();
                });
            }
        });
        let apps: Vec<App> = (1..=6)
            .map(|n| App {
                id: n.to_string(),
                name: format!("s{n}"),
                wordpress: true,
                kind: "WordPress".into(),
                status: "live".into(),
                client: None,
                url: None,
            })
            .collect();
        let mut got = Vec::new();
        run_all(
            &apps,
            |a| Request {
                url: format!("{base}/{}", a.id),
                token: "t".into(),
                argv: vec!["plugin".into(), "list".into()],
                no_backup: false,
                columns: None,
                target: format!("@{}", a.name),
            },
            &AtomicBool::new(false),
            |r| {
                got.push((
                    r.app.name.clone(),
                    r.code,
                    String::from_utf8_lossy(&r.out.stdout).to_string(),
                ))
            },
        );
        let names: Vec<&str> = got.iter().map(|g| g.0.as_str()).collect();
        assert_eq!(
            names,
            ["s1", "s2", "s3", "s4", "s5", "s6"],
            "in the apps' order"
        );
        assert_eq!(got[2].1, 1);
        assert_eq!(got[0].2, "site 1\n");
        assert!(got.iter().filter(|g| g.1 != 0).count() == 1);
    }
}
