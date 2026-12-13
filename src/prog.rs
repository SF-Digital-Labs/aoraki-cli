//! The name the CLI was run by (next spec §20): `aok` is the same binary
//! as `aoraki`, and hints name the command the person typed. `--version`
//! and the User-Agent keep `aoraki` (scripts, the installer, the formula
//! test and the console's version gate read them).

use std::ffi::OsStr;
use std::path::Path;
use std::sync::OnceLock;

/// `aok` when argv[0]'s file stem is `aok`, else `aoraki`.
pub fn prog() -> &'static str {
    static P: OnceLock<&'static str> = OnceLock::new();
    P.get_or_init(|| from_argv0(std::env::args_os().next().as_deref()))
}

pub fn from_argv0(argv0: Option<&OsStr>) -> &'static str {
    match argv0
        .map(Path::new)
        .and_then(Path::file_stem)
        .and_then(OsStr::to_str)
    {
        Some("aok") => "aok",
        _ => "aoraki",
    }
}

/// A message with its `` `aoraki …` `` hints in the name run by.
pub fn named(msg: &str) -> String {
    rename(msg, prog())
}

fn rename(msg: &str, prog: &str) -> String {
    if prog == "aoraki" {
        return msg.to_string();
    }
    msg.replace("`aoraki ", &format!("`{prog} "))
        .replace("`aoraki`", &format!("`{prog}`"))
}

/// `println!` with the hints renamed.
macro_rules! outln {
    ($($t:tt)*) => { println!("{}", $crate::prog::named(&format!($($t)*))) };
}

/// `eprintln!` with the hints renamed.
macro_rules! errln {
    ($($t:tt)*) => { eprintln!("{}", $crate::prog::named(&format!($($t)*))) };
}

pub(crate) use errln;
pub(crate) use outln;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_name_the_command_typed() {
        let os = |s: &str| Some(OsStr::new(s).to_owned());
        assert_eq!(from_argv0(os("aok").as_deref()), "aok");
        assert_eq!(from_argv0(os("/usr/local/bin/aok").as_deref()), "aok");
        assert_eq!(from_argv0(os("aok.exe").as_deref()), "aok");
        assert_eq!(
            from_argv0(os("/opt/homebrew/bin/aoraki").as_deref()),
            "aoraki"
        );
        assert_eq!(from_argv0(os("something-else").as_deref()), "aoraki");
        assert_eq!(from_argv0(None), "aoraki");
        let msg =
            "no remotes configured — run `aoraki login`; `aoraki` alone lists apps; aoraki 0.7.0";
        assert_eq!(
            rename(msg, "aok"),
            "no remotes configured — run `aok login`; `aok` alone lists apps; aoraki 0.7.0"
        );
        assert_eq!(rename(msg, "aoraki"), msg);
    }
}
