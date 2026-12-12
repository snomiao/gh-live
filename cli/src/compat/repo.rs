//! Repo resolution without spawning git.
//!
//! Lane B. `resolve(raw, env, cwd)`: `-R/--repo`, then `GH_REPO`, then `.git/config`. Reads the config directly:
//! it follows a worktree's `.git` file to its git dir and `commondir`, understands ssh and https remote URLs
//! (any case), applies `url.<base>.insteadOf` rewrites from the repo config and the user's global git config,
//! and uses `remote.<name>.gh-resolved` (`base` or `owner/name`) when `gh repo set-default` set one. Otherwise
//! exactly one distinct github.com repo among the remotes is required. The answers when we cannot be sure:
//! `Fallback(Host)` for a remote on another host, `Fallback(Repo)` for everything else (no repo, several repos,
//! unreadable or unusual config such as `include`), and gh decides.

use super::types::{Fallback, Raw, Reason, Repo, Res};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const HOSTS: [&str; 3] = ["github.com", "www.github.com", "ssh.github.com"];

fn is_github(host: &str) -> bool {
    HOSTS.iter().any(|h| h.eq_ignore_ascii_case(host))
}

/// Resolve the repo for this invocation. `env` looks up an environment variable (injected for tests).
pub fn resolve(raw: &Raw, env: &dyn Fn(&str) -> Option<String>, cwd: &Path) -> Res<Repo> {
    if let Some(flag) = raw.repo_flag() { return from_spec(flag); }
    if let Some(v) = env("GH_REPO").filter(|v| !v.is_empty()) { return from_spec(&v); }
    // git's own overrides change which repository `git` sees; we do not model them.
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_CONFIG", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_COUNT"].iter()
        .any(|k| env(k).is_some_and(|v| !v.is_empty()))
    {
        return Err(Fallback(Reason::Repo));
    }
    let git_dir = find_git_dir(cwd).ok_or(Fallback(Reason::Repo))?;
    let common = common_dir(&git_dir);
    let config = std::fs::read_to_string(common.join("config")).map_err(|_| Fallback(Reason::Repo))?;
    let home = env("HOME").or_else(|| env("USERPROFILE")).map(PathBuf::from);
    let xdg = env("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let global: String = global_config_paths(home.as_deref(), xdg.as_deref()).iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect::<Vec<_>>()
        .join("\n");
    from_config(&config, &global)
}

/// `OWNER/REPO`, `github.com/OWNER/REPO` or a plain `https://github.com/OWNER/REPO`, as typed after `-R` or in
/// `GH_REPO`. Strict on purpose: gh does not trim, does not drop a `.git` suffix from a plain name (that repo
/// does not exist) and only knows lower-case URL schemes, so each of those is gh's to report. The lenient
/// parsing is `parse_remote_url`, for the URLs in `.git/config`.
pub(crate) fn from_spec(spec: &str) -> Res<Repo> {
    if spec.contains("://") || spec.contains('@') {
        let plain = spec.starts_with("https://") || spec.starts_with("http://");
        if !plain || spec.contains('@') || spec.trim_end_matches('/').ends_with(".git") { return Err(Fallback(Reason::Repo)); }
        return parse_remote_url(spec);
    }
    // GitHub has no repo named `x.git`: gh asks for it and fails, so it is gh's to report.
    if spec.ends_with(".git") { return Err(Fallback(Reason::Repo)); }
    let parts: Vec<&str> = spec.split('/').collect();
    match parts.as_slice() {
        [owner, name] => repo_of(owner, name, false),
        [host, owner, name] if is_github(host) => repo_of(owner, name, false),
        [_, _, _] => Err(Fallback(Reason::Host)),
        _ => Err(Fallback(Reason::Repo)),
    }
}

/// `strip_git` drops a `.git` suffix: right for a git remote URL, wrong for `-R` and `GH_REPO`.
fn repo_of(owner: &str, name: &str, strip_git: bool) -> Res<Repo> {
    let name = if strip_git { name.strip_suffix(".git").unwrap_or(name) } else { name };
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if word(owner) && word(name) { Ok(Repo { owner: owner.to_string(), name: name.to_string() }) } else { Err(Fallback(Reason::Repo)) }
}

/// The repo of a git remote URL on github.com: `https://github.com/o/r.git`, `git@github.com:o/r`,
/// `ssh://git@github.com[:22]/o/r`, `git://github.com/o/r`. Credentials in the URL are dropped, never kept.
fn parse_remote_url(url: &str) -> Res<Repo> {
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(scheme.to_ascii_lowercase().as_str(), "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git") {
            return Err(Fallback(Reason::Repo));
        }
        let (authority, path) = rest.split_once('/').ok_or(Fallback(Reason::Repo))?;
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        (host_port.split(':').next().unwrap_or(""), path)
    } else if let Some((authority, path)) = url.split_once(':') {
        // scp-like: [user@]host:owner/name
        if authority.contains('/') || authority.is_empty() { return Err(Fallback(Reason::Repo)); }
        (authority.rsplit_once('@').map_or(authority, |(_, h)| h), path)
    } else {
        return Err(Fallback(Reason::Repo));
    };
    if !is_github(host) { return Err(Fallback(Reason::Host)); }
    let path = path.split(['?', '#']).next().unwrap_or("").trim_matches('/');
    let mut seg = path.split('/');
    match (seg.next(), seg.next(), seg.next()) {
        (Some(owner), Some(name), None) => repo_of(owner, name, true),
        _ => Err(Fallback(Reason::Repo)),
    }
}

/// Global git config files that can hold `insteadOf` rewrites.
fn global_config_paths(home: Option<&Path>, xdg: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(h) = home { v.push(h.join(".gitconfig")); }
    match (xdg, home) {
        (Some(x), _) => v.push(x.join("git").join("config")),
        (None, Some(h)) => v.push(h.join(".config").join("git").join("config")),
        _ => {}
    }
    v
}

/// The git dir for `cwd`: the nearest `.git` directory, or the target of a `.git` file (worktrees, submodules).
fn find_git_dir(cwd: &Path) -> Option<PathBuf> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        let dot = d.join(".git");
        if dot.is_dir() { return Some(dot); }
        if dot.is_file() {
            let text = std::fs::read_to_string(&dot).ok()?;
            let target = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
            let target = Path::new(target);
            return Some(if target.is_absolute() { target.to_path_buf() } else { d.join(target) });
        }
        dir = d.parent();
    }
    None
}

/// Where `config` lives: a worktree git dir points at the main one with `commondir`.
fn common_dir(git_dir: &Path) -> PathBuf {
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => {
            let p = Path::new(text.trim());
            if p.is_absolute() { p.to_path_buf() } else { git_dir.join(p) }
        }
        Err(_) => git_dir.to_path_buf(),
    }
}

/// The branch HEAD points at in the repo containing `cwd`, or None (detached HEAD, no repo).
/// For 0.5.1 (`NoArgPr`); the 0.5.0 commands do not call it.
pub fn current_branch(cwd: &Path) -> Option<String> {
    let git_dir = find_git_dir(cwd)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    head.trim().strip_prefix("ref: refs/heads/").map(str::to_string).filter(|b| !b.is_empty())
}

/// One `[section "subsection"]` key/value pair of a git config file.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    section: String,
    sub: Option<String>,
    key: String,
    value: String,
}

/// A small git-config reader: comments, `[a "b"]` headers, `key = value`, one-level quotes. It is enough for
/// remotes and `url.*.insteadOf`. `include` sections are reported as `None` (we do not follow them).
fn parse_config(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut cur: Option<(String, Option<String>)> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') { continue; }
        if let Some(head) = line.strip_prefix('[') {
            let Some(end) = head.find(']') else { cur = None; continue };
            let head = head[..end].trim();
            cur = Some(match head.split_once(char::is_whitespace) {
                Some((s, sub)) => {
                    let sub = sub.trim().trim_matches('"').replace("\\\"", "\"").replace("\\\\", "\\");
                    (s.to_ascii_lowercase(), Some(sub))
                }
                None => match head.split_once('.') {
                    // The old `[remote.origin]` spelling.
                    Some((s, sub)) => (s.to_ascii_lowercase(), Some(sub.to_string())),
                    None => (head.to_ascii_lowercase(), None),
                },
            });
            continue;
        }
        let Some((section, sub)) = &cur else { continue };
        let (key, value) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => (line, "true"),
        };
        let value = value.split(" #").next().unwrap_or(value).split(" ;").next().unwrap_or(value).trim();
        let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
        out.push(Entry { section: section.clone(), sub: sub.clone(), key: key.to_ascii_lowercase(), value: value.to_string() });
    }
    out
}

/// What we keep of one remote: its first `url` and its `gh-resolved` mark.
type RemoteInfo = (Option<String>, Option<String>);

fn has_include(entries: &[Entry]) -> bool {
    entries.iter().any(|e| e.section == "include" || e.section == "includeif")
}

fn from_config(local: &str, global: &str) -> Res<Repo> {
    let local = parse_config(local);
    // Remote definitions pulled in from other files are invisible to us: let gh decide.
    if has_include(&local) { return Err(Fallback(Reason::Repo)); }
    // `insteadOf`: longest matching prefix wins. Local rules and global ones count alike.
    let mut rewrites: Vec<(String, String)> = Vec::new(); // (prefix, replacement base)
    for e in local.iter().chain(parse_config(global).iter()) {
        if e.section == "url" && e.key == "insteadof" {
            if let Some(base) = &e.sub { rewrites.push((e.value.clone(), base.clone())); }
        }
    }
    let rewrite = |url: &str| -> String {
        match rewrites.iter().filter(|(p, _)| !p.is_empty() && url.starts_with(p.as_str())).max_by_key(|(p, _)| p.len()) {
            Some((p, base)) => format!("{base}{}", &url[p.len()..]),
            None => url.to_string(),
        }
    };

    // remote name => (first url, gh-resolved)
    let mut remotes: BTreeMap<String, RemoteInfo> = BTreeMap::new();
    for e in &local {
        if e.section != "remote" { continue }
        let Some(name) = &e.sub else { continue };
        let slot = remotes.entry(name.clone()).or_default();
        match e.key.as_str() {
            "url" if slot.0.is_none() => slot.0 = Some(e.value.clone()),
            "gh-resolved" => slot.1 = Some(e.value.clone()),
            _ => {}
        }
    }
    // gh's remote priority: upstream, github, origin, then the rest by name.
    let rank = |name: &str| ["upstream", "github", "origin"].iter().position(|p| *p == name).unwrap_or(3);
    let mut ordered: Vec<(&String, &RemoteInfo)> = remotes.iter().collect();
    ordered.sort_by_key(|(name, _)| rank(name));
    let mut repos: Vec<Repo> = Vec::new();
    let mut resolved: Option<Repo> = None;
    for (_, (url, mark)) in ordered {
        let Some(url) = url else { continue };
        let repo = parse_remote_url(rewrite(url).trim())?;
        match mark.as_deref() {
            Some("base") if resolved.is_none() => resolved = Some(repo.clone()),
            Some(m) if m.contains('/') && resolved.is_none() => resolved = Some(from_spec(m)?),
            _ => {}
        }
        if !repos.iter().any(|r| r.same_as(&repo.full())) { repos.push(repo); }
    }
    if let Some(r) = resolved { return Ok(r); }
    let mut it = repos.into_iter();
    match (it.next(), it.next()) {
        (Some(only), None) => Ok(only),
        _ => Err(Fallback(Reason::Repo)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::testutil::TempDir;

    fn no_env(_: &str) -> Option<String> { None }

    fn repo(owner: &str, name: &str) -> Repo { Repo { owner: owner.into(), name: name.into() } }

    #[test]
    fn spec_forms() {
        assert_eq!(from_spec("snomiao/otoji"), Ok(repo("snomiao", "otoji")));
        assert_eq!(from_spec("github.com/Snomiao/Otoji"), Ok(repo("Snomiao", "Otoji")));
        assert_eq!(from_spec("https://github.com/a/b"), Ok(repo("a", "b")));
        assert_eq!(from_spec("ghe.example.com/a/b"), Err(Fallback(Reason::Host)));
        for bad in ["", "a", "a/", "/b", "a/b/c/d", "a b/c", "a/b c"] {
            assert_eq!(from_spec(bad), Err(Fallback(Reason::Repo)), "{bad:?}");
        }
    }

    #[test]
    fn spec_is_strict_where_gh_is() {
        // gh: not trimmed, no .git strip on a plain name, lower-case schemes only.
        for bad in [
            " a/b", "a/b ", "a/b.git", "github.com/a/b.git", "https://github.com/a/b.git", "HTTPS://github.com/a/b",
            "git@github.com:a/b", "https://u@github.com/a/b", " https://github.com/a/b",
        ] {
            assert_eq!(from_spec(bad), Err(Fallback(Reason::Repo)), "{bad:?}");
        }
        // The lenient path stays for remotes in .git/config.
        assert_eq!(parse_remote_url("https://github.com/a/b.git"), Ok(repo("a", "b")));
        assert_eq!(from_config("[remote \"origin\"]\n url = https://github.com/a/b.git\n", ""), Ok(repo("a", "b")));
    }

    #[test]
    fn remote_url_forms() {
        for url in [
            "https://github.com/a/b.git", "https://github.com/a/b", "http://github.com/a/b/",
            "https://user:pw@github.com/a/b.git", "git@github.com:a/b.git", "github.com:a/b",
            "ssh://git@github.com/a/b.git", "ssh://git@github.com:22/a/b", "git://github.com/a/b.git",
            "ssh://git@ssh.github.com:443/a/b.git", "HTTPS://GitHub.COM/a/b",
        ] {
            assert_eq!(parse_remote_url(url), Ok(repo("a", "b")), "{url}");
        }
        assert_eq!(parse_remote_url("git@gitlab.com:a/b.git"), Err(Fallback(Reason::Host)));
        assert_eq!(parse_remote_url("https://ghe.corp/a/b"), Err(Fallback(Reason::Host)));
        assert_eq!(parse_remote_url("git@github-alias:a/b.git"), Err(Fallback(Reason::Host)));
        for bad in ["/srv/git/repo.git", "../x", "file:///x/y", "https://github.com/a", "https://github.com/a/b/c"] {
            assert_eq!(parse_remote_url(bad), Err(Fallback(Reason::Repo)), "{bad}");
        }
    }

    #[test]
    fn origin_only_and_mixed_case() {
        let cfg = "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = git@github.com:SnoMiao/Otoji.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n";
        assert_eq!(from_config(cfg, ""), Ok(repo("SnoMiao", "Otoji")));
    }

    #[test]
    fn same_repo_twice_is_not_ambiguous_but_two_repos_are() {
        let same = "[remote \"origin\"]\n url = https://github.com/a/b.git\n[remote \"backup\"]\n url = git@github.com:A/B.git\n";
        assert_eq!(from_config(same, ""), Ok(repo("a", "b")));
        let two = "[remote \"origin\"]\n url = https://github.com/me/b.git\n[remote \"upstream\"]\n url = https://github.com/a/b.git\n";
        assert_eq!(from_config(two, ""), Err(Fallback(Reason::Repo)));
    }

    #[test]
    fn gh_resolved_base_wins() {
        let cfg = "[remote \"origin\"]\n url = https://github.com/me/b.git\n[remote \"upstream\"]\n url = https://github.com/a/b.git\n gh-resolved = base\n";
        assert_eq!(from_config(cfg, ""), Ok(repo("a", "b")));
        let cfg = "[remote \"origin\"]\n url = https://github.com/me/b.git\n gh-resolved = other/thing\n[remote \"upstream\"]\n url = https://github.com/a/b.git\n";
        assert_eq!(from_config(cfg, ""), Ok(repo("other", "thing")));
    }

    #[test]
    fn a_non_github_remote_is_not_served() {
        assert_eq!(from_config("[remote \"origin\"]\n url = git@gitlab.com:a/b.git\n", ""), Err(Fallback(Reason::Host)));
        let mixed = "[remote \"origin\"]\n url = git@github.com:a/b.git\n[remote \"gl\"]\n url = git@gitlab.com:a/b.git\n";
        assert_eq!(from_config(mixed, ""), Err(Fallback(Reason::Host)));
    }

    #[test]
    fn no_remotes_means_gh_decides() {
        assert_eq!(from_config("[core]\n bare = false\n", ""), Err(Fallback(Reason::Repo)));
        assert_eq!(from_config("[remote \"origin\"]\n fetch = x\n", ""), Err(Fallback(Reason::Repo)));
    }

    #[test]
    fn include_sections_make_it_fall_back() {
        let cfg = "[include]\n path = ../extra\n[remote \"origin\"]\n url = git@github.com:a/b.git\n";
        assert_eq!(from_config(cfg, ""), Err(Fallback(Reason::Repo)));
    }

    #[test]
    fn instead_of_rewrites_apply_from_local_and_global_config() {
        let local = "[remote \"origin\"]\n url = git@github.com:symval/x.git\n";
        let global = "[url \"git@github-alias:symval/\"]\n\tinsteadOf = git@github.com:symval/\n";
        // Rewritten to an ssh alias host, which is not github.com.
        assert_eq!(from_config(local, global), Err(Fallback(Reason::Host)));
        // A rewrite that stays on github.com.
        let global = "[url \"https://github.com/\"]\n insteadOf = gh:\n";
        let local = "[remote \"origin\"]\n url = gh:a/b\n";
        assert_eq!(from_config(local, global), Ok(repo("a", "b")));
        // The longest prefix wins.
        let global = "[url \"https://gitlab.com/\"]\n insteadOf = gh:\n[url \"https://github.com/a/\"]\n insteadOf = gh:a/\n";
        assert_eq!(from_config("[remote \"o\"]\n url = gh:a/b\n", global), Ok(repo("a", "b")));
    }

    #[test]
    fn comments_and_quotes_in_the_config() {
        let cfg = "# c\n[remote \"origin\"] ; trailing\n\turl = \"https://github.com/a/b.git\" # note\n";
        assert_eq!(from_config(cfg, ""), Ok(repo("a", "b")));
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn flag_then_env_then_config() {
        let tmp = TempDir::new("repo-order");
        write(&tmp.path().join(".git/config"), "[remote \"origin\"]\n url = git@github.com:cfg/repo.git\n");
        let env_repo = |k: &str| (k == "GH_REPO").then(|| "envo/envr".to_string());
        let mut raw = Raw::default();
        assert_eq!(resolve(&raw, &env_repo, tmp.path()), Ok(repo("envo", "envr")));
        raw.values.insert("repo".into(), vec!["flag/repo".into()]);
        assert_eq!(resolve(&raw, &env_repo, tmp.path()), Ok(repo("flag", "repo")));
        assert_eq!(resolve(&Raw::default(), &no_env, tmp.path()), Ok(repo("cfg", "repo")));
    }

    #[test]
    fn a_subdirectory_finds_the_repo_above() {
        let tmp = TempDir::new("repo-subdir");
        write(&tmp.path().join(".git/config"), "[remote \"origin\"]\n url = git@github.com:a/b.git\n");
        std::fs::create_dir_all(tmp.path().join("x/y")).unwrap();
        assert_eq!(resolve(&Raw::default(), &no_env, &tmp.path().join("x/y")), Ok(repo("a", "b")));
    }

    #[test]
    fn no_git_dir_means_gh_decides() {
        let tmp = TempDir::new("repo-none");
        // The temp dir may sit inside a repo on some machines; use a path guaranteed to have no .git above it
        // only when it does not. Otherwise this assertion cannot hold, so skip it.
        if find_git_dir(tmp.path()).is_none() {
            assert_eq!(resolve(&Raw::default(), &no_env, tmp.path()), Err(Fallback(Reason::Repo)));
        }
    }

    #[test]
    fn worktree_git_file_and_commondir() {
        let tmp = TempDir::new("repo-worktree");
        let main = tmp.path().join("main");
        write(&main.join(".git/config"), "[remote \"origin\"]\n url = https://github.com/wt/repo.git\n");
        write(&main.join(".git/worktrees/w1/commondir"), "../..\n");
        write(&main.join(".git/worktrees/w1/HEAD"), "ref: refs/heads/feature/x\n");
        let wt = tmp.path().join("wt");
        write(&wt.join(".git"), &format!("gitdir: {}\n", main.join(".git/worktrees/w1").display()));
        assert_eq!(resolve(&Raw::default(), &no_env, &wt), Ok(repo("wt", "repo")));
        assert_eq!(current_branch(&wt), Some("feature/x".to_string()));
        // A relative gitdir works too.
        let wt2 = tmp.path().join("wt2");
        write(&wt2.join(".git"), "gitdir: ../main/.git/worktrees/w1\n");
        assert_eq!(resolve(&Raw::default(), &no_env, &wt2), Ok(repo("wt", "repo")));
    }

    #[test]
    fn current_branch_reads_head() {
        let tmp = TempDir::new("repo-head");
        write(&tmp.path().join(".git/HEAD"), "ref: refs/heads/main\n");
        assert_eq!(current_branch(tmp.path()), Some("main".to_string()));
        write(&tmp.path().join(".git/HEAD"), "0123456789abcdef0123456789abcdef01234567\n");
        assert_eq!(current_branch(tmp.path()), None);
    }

    #[test]
    fn git_env_overrides_make_it_fall_back() {
        let tmp = TempDir::new("repo-gitdir-env");
        write(&tmp.path().join(".git/config"), "[remote \"origin\"]\n url = git@github.com:a/b.git\n");
        let env = |k: &str| (k == "GIT_DIR").then(|| "/elsewhere".to_string());
        assert_eq!(resolve(&Raw::default(), &env, tmp.path()), Err(Fallback(Reason::Repo)));
        // An explicit -R still wins over the overrides.
        let mut raw = Raw::default();
        raw.values.insert("repo".into(), vec!["a/b".into()]);
        assert_eq!(resolve(&raw, &env, tmp.path()), Ok(repo("a", "b")));
    }

    #[test]
    fn global_config_is_read_from_home() {
        let tmp = TempDir::new("repo-home");
        let home = tmp.path().join("home");
        write(&home.join(".gitconfig"), "[url \"git@github-alias:me/\"]\n insteadOf = git@github.com:me/\n");
        let work = tmp.path().join("work");
        write(&work.join(".git/config"), "[remote \"origin\"]\n url = git@github.com:me/x.git\n");
        let home_s = home.to_string_lossy().to_string();
        let env = move |k: &str| (k == "HOME").then(|| home_s.clone());
        assert_eq!(resolve(&Raw::default(), &env, &work), Err(Fallback(Reason::Host)));
        assert_eq!(resolve(&Raw::default(), &no_env, &work), Ok(repo("me", "x")));
    }
}
