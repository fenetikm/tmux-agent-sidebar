//! Spawn external commands by absolute path.
//!
//! `Command::new("tmux")` on macOS goes through `posix_spawnp`, which tries
//! `posix_spawn` once per `PATH` entry until one succeeds — and every failed
//! attempt still consumes a PID. With a long `PATH` (a dozen directories in
//! front of `/opt/homebrew/bin` is common) each `tmux`, `git` or `ps` call
//! burned ~14 PIDs, and the sidebar makes several such calls a second per
//! instance. Resolving the program once and spawning it by absolute path
//! makes every call cost exactly one PID, whatever `PATH` looks like.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// A `Command` for `program`, run by its absolute path when it can be found
/// on `PATH`. Use this instead of `Command::new` for anything looked up by
/// bare name.
///
/// Falls back to the bare name when the program is not found, so a missing
/// binary still surfaces the usual spawn error. Misses are not cached, so a
/// program installed after the sidebar started is picked up on the next
/// call.
pub fn command(program: &str) -> Command {
    match resolve(program) {
        Some(path) => Command::new(path),
        None => Command::new(program),
    }
}

/// Absolute path of `program`, resolved against the process `PATH` once and
/// then served from a cache. A cached path that has since disappeared (e.g.
/// a package-manager upgrade moved it) is resolved again.
pub fn resolve(program: &str) -> Option<PathBuf> {
    static CACHE: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);

    if let Some(path) = cache.lock().ok()?.get(program).cloned()
        && is_executable(&path)
    {
        return Some(path);
    }

    let path_var = std::env::var_os("PATH")?;
    let found = resolve_in(program, &path_var)?;
    if let Ok(mut cache) = cache.lock() {
        cache.insert(program.to_string(), found.clone());
    }
    Some(found)
}

/// Pure lookup of `program` in a `PATH`-style list, in order.
///
/// Empty and relative entries are skipped: `execvp` resolves those against
/// the current directory at spawn time, and caching such a result would pin
/// whatever the cwd happened to be on the first call. A `program` that
/// already contains a `/` is not looked up at all, matching `execvp`.
pub fn resolve_in(program: &str, path_var: &OsStr) -> Option<PathBuf> {
    if program.is_empty() || program.contains('/') {
        return None;
    }
    std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn make_file(dir: &Path, name: &str, mode: u32) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn path_of(dirs: &[&Path]) -> OsString {
        std::env::join_paths(dirs).unwrap()
    }

    #[test]
    fn first_executable_match_in_path_order_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        let expected = make_file(&b, "tool", 0o755);
        make_file(&tmp.path().join("c"), "tool", 0o755);

        let path = path_of(&[&a, &b, &tmp.path().join("c")]);
        assert_eq!(resolve_in("tool", &path), Some(expected));
    }

    #[test]
    fn non_executable_files_and_directories_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain");
        let dir = tmp.path().join("dir");
        let real = tmp.path().join("real");
        make_file(&plain, "tool", 0o644);
        std::fs::create_dir_all(dir.join("tool")).unwrap();
        let expected = make_file(&real, "tool", 0o755);

        let path = path_of(&[&plain, &dir, &real]);
        assert_eq!(resolve_in("tool", &path), Some(expected));
    }

    #[test]
    fn empty_and_relative_entries_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let expected = make_file(&tmp.path().join("bin"), "tool", 0o755);
        let mut path = OsString::from(":.:relative/bin:");
        path.push(tmp.path().join("bin"));

        assert_eq!(resolve_in("tool", &path), Some(expected));
    }

    #[test]
    fn missing_program_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let path = path_of(&[tmp.path()]);
        assert_eq!(resolve_in("definitely-not-a-real-binary-xyz", &path), None);
    }

    #[test]
    fn names_with_a_slash_or_empty_are_not_looked_up() {
        let path = OsString::from("/bin:/usr/bin");
        assert_eq!(resolve_in("/bin/sh", &path), None);
        assert_eq!(resolve_in("bin/sh", &path), None);
        assert_eq!(resolve_in("", &path), None);
    }

    #[test]
    fn command_runs_a_found_program_by_absolute_path() {
        let cmd = command("sh");
        assert!(
            Path::new(cmd.get_program()).is_absolute(),
            "expected absolute program path, got {:?}",
            cmd.get_program()
        );
        let out = command("sh").args(["-c", "printf ok"]).output().unwrap();
        assert_eq!(out.stdout, b"ok");
    }

    #[test]
    fn command_falls_back_to_bare_name_when_missing() {
        let cmd = command("definitely-not-a-real-binary-xyz");
        assert_eq!(cmd.get_program(), "definitely-not-a-real-binary-xyz");
    }
}
