//! `gh-live shim install|uninstall|status`.
//!
//! Lane B. `install [dir]` creates a `gh` symlink to this binary (default `~/.gh-live/bin`), prints the PATH line to
//! add and never edits shell rc files. `uninstall` removes it, but only when it is ours (a symlink to a gh-live
//! binary), never a real gh. `status` shows where it is and whether PATH finds it first. Each returns the process
//! exit code. The functions split into a pure core that returns `(code, text)` and thin printers.
//! On Windows a symlink needs privileges, so the shim is a copy named `gh.exe`.

use super::realgh;
use std::path::{Path, PathBuf};

#[cfg(windows)]
const SHIM_NAME: &str = "gh.exe";
#[cfg(not(windows))]
const SHIM_NAME: &str = "gh";

/// What a command prints, and its exit code.
pub struct Report {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Report {
    fn ok(out: String) -> Self { Report { code: 0, out, err: String::new() } }
    fn fail(err: String) -> Self { Report { code: 1, out: String::new(), err } }
}

fn default_dir(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| h.join(".gh-live").join("bin"))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

fn print(r: Report) -> i32 {
    if !r.out.is_empty() { print!("{}", r.out); }
    if !r.err.is_empty() { eprint!("{}", r.err); }
    r.code
}

/// `gh-live shim install [dir]`.
pub fn install(dir: Option<&Path>) -> i32 {
    let me = std::env::current_exe().ok();
    print(install_in(dir, home().as_deref(), me.as_deref(), &std::env::var_os("PATH").unwrap_or_default()))
}

/// `gh-live shim uninstall [dir]`.
pub fn uninstall(dir: Option<&Path>) -> i32 {
    let me = std::env::current_exe().ok();
    print(uninstall_in(dir, home().as_deref(), me.as_deref()))
}

/// `gh-live shim status [dir]`.
pub fn status(dir: Option<&Path>) -> i32 {
    let me = std::env::current_exe().ok();
    print(status_in(dir, home().as_deref(), me.as_deref(), &std::env::var_os("PATH").unwrap_or_default()))
}

fn resolve_dir(dir: Option<&Path>, home: Option<&Path>) -> Result<PathBuf, String> {
    match dir {
        Some(d) => Ok(d.to_path_buf()),
        None => default_dir(home).ok_or_else(|| "gh-live: cannot find your home directory; pass a directory: gh-live shim install <dir>\n".to_string()),
    }
}

/// Whether the shim file in `dir` is ours: a link or copy of a gh-live binary.
fn is_ours(shim: &Path, me: Option<&Path>) -> bool {
    if let Ok(target) = std::fs::read_link(shim) {
        let named = target.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.starts_with("gh-live"));
        let same = match (shim.canonicalize().ok(), me.and_then(|m| m.canonicalize().ok())) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        return named || same;
    }
    // A plain file (the Windows copy): ours only if it is the same size as this binary.
    match (std::fs::metadata(shim), me.and_then(|m| std::fs::metadata(m).ok())) {
        (Ok(a), Some(b)) => cfg!(windows) && a.is_file() && a.len() == b.len(),
        _ => false,
    }
}

pub(crate) fn install_in(dir: Option<&Path>, home: Option<&Path>, me: Option<&Path>, path_var: &std::ffi::OsStr) -> Report {
    let dir = match resolve_dir(dir, home) { Ok(d) => d, Err(e) => return Report::fail(e) };
    let Some(me) = me.and_then(|m| m.canonicalize().ok()) else {
        return Report::fail("gh-live: cannot locate this executable\n".into());
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Report::fail(format!("gh-live: cannot create {}: {e}\n", dir.display()));
    }
    let shim = dir.join(SHIM_NAME);
    let mut note = String::new();
    if shim.symlink_metadata().is_ok() {
        if !is_ours(&shim, Some(&me)) {
            return Report::fail(format!("gh-live: {} exists and is not a gh-live shim; not touching it\n", shim.display()));
        }
        if shim.canonicalize().ok().as_deref() == Some(me.as_path()) {
            note.push_str(&format!("shim already installed: {} -> {}\n", shim.display(), me.display()));
        } else if let Err(e) = std::fs::remove_file(&shim) {
            return Report::fail(format!("gh-live: cannot replace {}: {e}\n", shim.display()));
        }
    }
    if shim.symlink_metadata().is_err() {
        if let Err(e) = link(&me, &shim) {
            return Report::fail(format!("gh-live: cannot create {}: {e}\n", shim.display()));
        }
        note.push_str(&format!("installed {} -> {}\n", shim.display(), me.display()));
    }
    let dir_s = dir.display();
    note.push_str(&format!("Put it first in PATH (this is not done for you):\n  export PATH=\"{dir_s}:$PATH\"      # bash, zsh\n  fish_add_path -m {dir_s}   # fish\n"));
    let real = realgh::find_in(&|k| (k == "PATH").then(|| path_var.to_os_string()), Some(&me));
    match real {
        Some(r) => note.push_str(&format!("Real gh (used for everything we do not serve): {}\n", r.display())),
        None => note.push_str("warning: no real gh found on PATH besides the shim; commands we do not serve will fail until gh is installed\n"),
    }
    Report::ok(note)
}

#[cfg(unix)]
fn link(target: &Path, shim: &Path) -> std::io::Result<()> { std::os::unix::fs::symlink(target, shim) }

#[cfg(not(unix))]
fn link(target: &Path, shim: &Path) -> std::io::Result<()> { std::fs::copy(target, shim).map(|_| ()) }

pub(crate) fn uninstall_in(dir: Option<&Path>, home: Option<&Path>, me: Option<&Path>) -> Report {
    let dir = match resolve_dir(dir, home) { Ok(d) => d, Err(e) => return Report::fail(e) };
    let shim = dir.join(SHIM_NAME);
    if shim.symlink_metadata().is_err() {
        return Report::ok(format!("no shim at {}\n", shim.display()));
    }
    if !is_ours(&shim, me) {
        return Report::fail(format!("gh-live: {} is not a gh-live shim; not removing it\n", shim.display()));
    }
    match std::fs::remove_file(&shim) {
        Ok(()) => Report::ok(format!("removed {}\n", shim.display())),
        Err(e) => Report::fail(format!("gh-live: cannot remove {}: {e}\n", shim.display())),
    }
}

pub(crate) fn status_in(dir: Option<&Path>, home: Option<&Path>, me: Option<&Path>, path_var: &std::ffi::OsStr) -> Report {
    let dir = match resolve_dir(dir, home) { Ok(d) => d, Err(e) => return Report::fail(e) };
    let shim = dir.join(SHIM_NAME);
    let installed = shim.symlink_metadata().is_ok() && is_ours(&shim, me);
    let mut out = String::new();
    if installed {
        out.push_str(&format!("shim: {} (installed)\n", shim.display()));
    } else if shim.symlink_metadata().is_ok() {
        out.push_str(&format!("shim: {} exists but is not a gh-live shim\n", shim.display()));
    } else {
        out.push_str(&format!("shim: not installed (would be {})\n", shim.display()));
    }
    let first_gh = std::env::split_paths(path_var)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(SHIM_NAME))
        .find(|p| p.is_file());
    let first_is_shim = match (&first_gh, installed) {
        (Some(p), true) => p.canonicalize().ok().zip(shim.canonicalize().ok()).is_some_and(|(a, b)| a == b),
        _ => false,
    };
    match &first_gh {
        Some(p) => out.push_str(&format!("first gh on PATH: {}{}\n", p.display(), if first_is_shim { " (the shim)" } else { "" })),
        None => out.push_str("first gh on PATH: none\n"),
    }
    match realgh::find_in(&|k| (k == "PATH").then(|| path_var.to_os_string()), me) {
        Some(r) => out.push_str(&format!("real gh: {}\n", r.display())),
        None => out.push_str("real gh: not found\n"),
    }
    if installed && !first_is_shim {
        out.push_str(&format!("PATH does not find the shim first. Add: export PATH=\"{}:$PATH\"\n", dir.display()));
    }
    Report { code: if installed && first_is_shim { 0 } else { 1 }, out, err: String::new() }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::compat::testutil::{executable, TempDir};
    use std::ffi::OsString;

    fn path_of(dirs: &[&Path]) -> OsString { std::env::join_paths(dirs).unwrap() }

    struct Fixture {
        tmp: TempDir,
        me: PathBuf,
        real_dir: PathBuf,
    }

    fn fixture(name: &str) -> Fixture {
        let tmp = TempDir::new(name);
        let me = tmp.path().join("pkg/gh-live");
        executable(&me, "#!/bin/sh\n");
        let real = tmp.path().join("realbin/gh");
        executable(&real, "#!/bin/sh\n");
        let real_dir = real.parent().unwrap().to_path_buf();
        Fixture { tmp, me, real_dir }
    }

    #[test]
    fn install_creates_a_symlink_and_prints_the_path_line() {
        let f = fixture("shim-install");
        let dir = f.tmp.path().join("shimdir");
        let r = install_in(Some(&dir), None, Some(&f.me), &path_of(&[&f.real_dir]));
        assert_eq!(r.code, 0, "{}", r.err);
        let link = dir.join("gh");
        assert_eq!(std::fs::read_link(&link).unwrap(), f.me.canonicalize().unwrap());
        assert!(r.out.contains(&format!("export PATH=\"{}:$PATH\"", dir.display())), "{}", r.out);
        assert!(r.out.contains("Real gh") && r.out.contains("realbin/gh"), "{}", r.out);
    }

    #[test]
    fn install_twice_is_fine_and_default_dir_is_under_home() {
        let f = fixture("shim-twice");
        let home = f.tmp.path().join("home");
        let path = path_of(&[&f.real_dir]);
        assert_eq!(install_in(None, Some(&home), Some(&f.me), &path).code, 0);
        let again = install_in(None, Some(&home), Some(&f.me), &path);
        assert_eq!(again.code, 0);
        assert!(again.out.contains("already installed"), "{}", again.out);
        assert!(home.join(".gh-live/bin/gh").symlink_metadata().is_ok());
    }

    #[test]
    fn install_never_overwrites_a_foreign_gh() {
        let f = fixture("shim-foreign");
        let dir = f.tmp.path().join("d");
        executable(&dir.join("gh"), "#!/bin/sh\necho real\n");
        let r = install_in(Some(&dir), None, Some(&f.me), &path_of(&[&f.real_dir]));
        assert_eq!(r.code, 1);
        assert!(r.err.contains("not a gh-live shim"), "{}", r.err);
        assert_eq!(std::fs::read_to_string(dir.join("gh")).unwrap(), "#!/bin/sh\necho real\n");
    }

    #[test]
    fn install_warns_when_there_is_no_real_gh() {
        let f = fixture("shim-noreal");
        let r = install_in(Some(&f.tmp.path().join("d")), None, Some(&f.me), &OsString::new());
        assert_eq!(r.code, 0);
        assert!(r.out.contains("warning: no real gh"), "{}", r.out);
    }

    #[test]
    fn install_without_home_or_dir_says_what_to_do() {
        let f = fixture("shim-nohome");
        let r = install_in(None, None, Some(&f.me), &OsString::new());
        assert_eq!(r.code, 1);
        assert!(r.err.contains("pass a directory"), "{}", r.err);
    }

    #[test]
    fn uninstall_removes_only_our_shim() {
        let f = fixture("shim-uninstall");
        let dir = f.tmp.path().join("d");
        assert!(uninstall_in(Some(&dir), None, Some(&f.me)).out.contains("no shim"));
        install_in(Some(&dir), None, Some(&f.me), &OsString::new());
        let r = uninstall_in(Some(&dir), None, Some(&f.me));
        assert_eq!((r.code, dir.join("gh").symlink_metadata().is_err()), (0, true), "{}{}", r.out, r.err);
        // A symlink to the real gh is not ours.
        std::os::unix::fs::symlink(f.real_dir.join("gh"), dir.join("gh")).unwrap();
        let r = uninstall_in(Some(&dir), None, Some(&f.me));
        assert_eq!(r.code, 1);
        assert!(dir.join("gh").symlink_metadata().is_ok(), "the real gh link must stay");
    }

    #[test]
    fn status_reports_installed_and_first_on_path() {
        let f = fixture("shim-status");
        let dir = f.tmp.path().join("d");
        let r = status_in(Some(&dir), None, Some(&f.me), &path_of(&[&f.real_dir]));
        assert_eq!(r.code, 1);
        assert!(r.out.contains("not installed"), "{}", r.out);
        install_in(Some(&dir), None, Some(&f.me), &path_of(&[&f.real_dir]));
        let behind = status_in(Some(&dir), None, Some(&f.me), &path_of(&[&f.real_dir, &dir]));
        assert_eq!(behind.code, 1);
        assert!(behind.out.contains("PATH does not find the shim first"), "{}", behind.out);
        let first = status_in(Some(&dir), None, Some(&f.me), &path_of(&[&dir, &f.real_dir]));
        assert_eq!(first.code, 0, "{}", first.out);
        assert!(first.out.contains("(the shim)") && first.out.contains("real gh:") && first.out.contains("realbin/gh"), "{}", first.out);
    }
}
