//! PATH lookup for agent CLIs. On Windows, `Command::new("claude")` does not
//! find npm `.cmd` shims, so the executable is resolved to a full path with
//! the extension that actually exists (PATHEXT, then `.ps1`).

use std::path::PathBuf;

/// Full path of the first executable called `name` on PATH, or `None`.
pub fn resolve_exe(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    find_in(&dirs, name, &executable_exts())
}

/// Extensions tried after the bare name, in priority order.
pub fn executable_exts() -> Vec<String> {
    if !cfg!(windows) {
        return vec![String::new()];
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let mut exts: Vec<String> = pathext
        .split(';')
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(str::to_string)
        .collect();
    if !exts.iter().any(|ext| ext.eq_ignore_ascii_case(".ps1")) {
        exts.push(".ps1".into());
    }
    exts
}

/// Pure search: for each directory in order, try each extension in order.
/// Only regular files match.
pub fn find_in(dirs: &[PathBuf], name: &str, exts: &[String]) -> Option<PathBuf> {
    dirs.iter()
        .flat_map(|dir| exts.iter().map(move |ext| dir.join(format!("{name}{ext}"))))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Temp directory removed on drop. Built from pid + nanos so parallel runs do not clash.
    struct TempTree(PathBuf);

    impl TempTree {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let root = std::env::temp_dir()
                .join(format!("dragon-which-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn dir(&self, name: &str) -> PathBuf {
            let dir = self.0.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn touch(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), b"").unwrap();
    }

    fn exts(list: &[&str]) -> Vec<String> {
        list.iter().map(|ext| ext.to_string()).collect()
    }

    #[test]
    fn finds_cmd_shim_by_extension() {
        let tree = TempTree::new("shim");
        let npm = tree.dir("npm");
        touch(&npm, "claude.cmd");
        let found = find_in(
            std::slice::from_ref(&npm),
            "claude",
            &exts(&[".exe", ".cmd", ".ps1"]),
        );
        assert_eq!(found, Some(npm.join("claude.cmd")));
    }

    #[test]
    fn earlier_directory_wins_over_extension_order() {
        let tree = TempTree::new("order");
        let first = tree.dir("first");
        let second = tree.dir("second");
        touch(&first, "codex.exe");
        touch(&second, "codex.cmd");
        let found = find_in(&[first.clone(), second], "codex", &exts(&[".cmd", ".exe"]));
        assert_eq!(found, Some(first.join("codex.exe")));
    }

    #[test]
    fn extension_order_breaks_ties_inside_one_directory() {
        let tree = TempTree::new("ties");
        let dir = tree.dir("bin");
        touch(&dir, "pi.exe");
        touch(&dir, "pi.cmd");
        let found = find_in(std::slice::from_ref(&dir), "pi", &exts(&[".cmd", ".exe"]));
        assert_eq!(found, Some(dir.join("pi.cmd")));
    }

    #[test]
    fn missing_name_returns_none() {
        let tree = TempTree::new("missing");
        let dir = tree.dir("bin");
        touch(&dir, "other.exe");
        assert_eq!(find_in(&[dir], "claude", &exts(&[".exe", ".cmd"])), None);
    }

    #[test]
    fn directories_do_not_match() {
        let tree = TempTree::new("dirs");
        let dir = tree.dir("bin");
        std::fs::create_dir_all(dir.join("opencode.exe")).unwrap();
        assert_eq!(find_in(&[dir], "opencode", &exts(&[".exe"])), None);
    }

    #[test]
    fn bare_name_matches_when_no_extension_listed() {
        let tree = TempTree::new("bare");
        let dir = tree.dir("bin");
        touch(&dir, "pi");
        assert_eq!(
            find_in(std::slice::from_ref(&dir), "pi", &exts(&[""])),
            Some(dir.join("pi"))
        );
    }

    #[test]
    fn executable_exts_always_offers_ps1_on_windows() {
        let list = executable_exts();
        if cfg!(windows) {
            assert!(list.iter().any(|ext| ext.eq_ignore_ascii_case(".ps1")));
        } else {
            assert_eq!(list, vec![String::new()]);
        }
    }
}
