//! File mentions for the `@` menu of the chat input (feature 064).
//!
//! Scanning and filtering are pure (root in, relative paths out) so they can be
//! tested with temp dirs; `FileCache` runs the scan on a worker thread, once per
//! cwd. File contents are never read. Menu interaction lives in `app.rs`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use crate::skills::MenuRow;

/// Entries (files and dirs) kept from one scan.
pub const MAX_ENTRIES: usize = 5000;
/// Directory levels below the cwd that are listed.
pub const MAX_DEPTH: usize = 8;
/// Matches shown in the dropdown.
const MAX_RESULTS: usize = 50;
const GITIGNORE: &str = ".gitignore";
/// Never listed, whatever the `.gitignore` says.
const SKIP_DIRS: [&str; 3] = [".git", "target", "node_modules"];

/// The simple part of a `.gitignore`: plain names (`foo`), directories
/// (`build/`) and extensions (`*.log`). Negations and paths are ignored.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ignore {
    names: Vec<String>,
    dir_names: Vec<String>,
    suffixes: Vec<String>,
}

impl Ignore {
    pub fn parse(text: &str) -> Self {
        let mut ignore = Self::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                continue;
            }
            let line = line.trim_start_matches('/');
            if let Some(ext) = line.strip_prefix("*.")
                && !ext.is_empty()
                && !ext.contains(['/', '*'])
            {
                ignore.suffixes.push(format!(".{ext}"));
            } else if let Some(dir) = line.strip_suffix('/')
                && !dir.is_empty()
                && !dir.contains('/')
            {
                ignore.dir_names.push(dir.to_string());
            } else if !line.contains(['/', '*']) {
                ignore.names.push(line.to_string());
            }
        }
        ignore
    }

    pub fn ignores(&self, name: &str, is_dir: bool) -> bool {
        self.names.iter().any(|n| n == name)
            || (is_dir && self.dir_names.iter().any(|n| n == name))
            || self.suffixes.iter().any(|s| name.ends_with(s.as_str()))
    }
}

/// Relative paths under `root` with `/` separators; directories end with `/`.
/// Sorted. Symlinks are skipped (no loops), the `.gitignore` of `root` applies.
pub fn scan(root: &Path) -> Vec<String> {
    scan_with(root, MAX_ENTRIES, MAX_DEPTH)
}

/// `scan` with explicit caps. Breadth first, so the cap keeps shallow entries.
pub fn scan_with(root: &Path, max_entries: usize, max_depth: usize) -> Vec<String> {
    let ignore = fs::read_to_string(root.join(GITIGNORE))
        .map(|text| Ignore::parse(&text))
        .unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut queue: VecDeque<(PathBuf, String, usize)> =
        VecDeque::from([(root.to_path_buf(), String::new(), 0)]);
    while let Some((dir, rel, depth)) = queue.pop_front() {
        if out.len() >= max_entries {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<fs::DirEntry> = entries.flatten().collect();
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            if out.len() >= max_entries {
                break;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let is_dir = file_type.is_dir();
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP_DIRS.contains(&name.as_str()) || ignore.ignores(&name, is_dir) {
                continue;
            }
            let path = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if is_dir {
                out.push(format!("{path}/"));
                if depth + 1 < max_depth {
                    queue.push_back((entry.path(), path, depth + 1));
                }
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Lowercase characters of `text` (one char per char, so indexes line up).
fn lower(text: &str) -> Vec<char> {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// First and last index of a greedy subsequence match of `needle` in `hay`.
fn subsequence(hay: &[char], needle: &[char]) -> Option<(usize, usize)> {
    let mut matched = 0;
    let mut first = None;
    let mut last = 0;
    for (pos, c) in hay.iter().enumerate() {
        if matched < needle.len() && *c == needle[matched] {
            first.get_or_insert(pos);
            last = pos;
            matched += 1;
        }
    }
    (matched == needle.len()).then(|| (first.unwrap_or(0), last))
}

/// Score of `path` for `needle` (lowercase), `None` when it does not match.
/// The file name matching weighs most, then a path starting with the query;
/// gaps between matched letters lower the score.
fn score(path: &str, needle: &[char]) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay = lower(path);
    let (first, last) = subsequence(&hay, needle)?;
    let trimmed = path.trim_end_matches('/');
    let name_start = trimmed.rfind('/').map_or(0, |i| i + 1);
    let name = lower(&trimmed[name_start..]);
    let mut score = 0;
    if subsequence(&name, needle).is_some() {
        score += 100;
        if name.starts_with(needle) {
            score += 50;
        }
    }
    if hay.starts_with(needle) {
        score += 30;
    }
    score -= (last - first + 1 - needle.len()) as i32;
    Some(score)
}

/// Entries matching `query` as a fuzzy subsequence, best first (at most 50).
/// Ties go to the shorter path, then alphabetically. Empty query: all, shortest first.
pub fn filter<'a>(files: &'a [String], query: &str) -> Vec<&'a str> {
    let needle = lower(query.trim());
    let mut scored: Vec<(i32, &str)> = files
        .iter()
        .filter_map(|f| score(f, &needle).map(|s| (s, f.as_str())))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.len().cmp(&b.1.len()))
            .then(a.1.cmp(b.1))
    });
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, f)| f)
        .collect()
}

/// Dropdown rows for matched paths. Dirs insert `@dir/` with no space so the
/// user can keep typing inside them; files insert `@file ` with a space.
pub fn menu_rows(paths: &[&str]) -> Vec<MenuRow> {
    paths
        .iter()
        .map(|path| MenuRow {
            label: format!("@{path}"),
            insert: if path.ends_with('/') {
                format!("@{path}")
            } else {
                format!("@{path} ")
            },
            detail: String::new(),
            tag: String::new(),
        })
        .collect()
}

/// File lists per cwd, filled by worker threads so the input never blocks.
/// Only the current cwd is kept: asking for another drops the rest.
pub struct FileCache {
    ready: HashMap<PathBuf, Vec<String>>,
    pending: HashSet<PathBuf>,
    tx: Sender<(PathBuf, Vec<String>)>,
    rx: Receiver<(PathBuf, Vec<String>)>,
}

impl FileCache {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            ready: HashMap::new(),
            pending: HashSet::new(),
            tx,
            rx,
        }
    }

    /// Discard cached and in-flight scans, including results arriving later.
    pub fn invalidate(&mut self) {
        self.ready.clear();
        self.pending.clear();
        let (tx, rx) = mpsc::channel();
        self.tx = tx;
        self.rx = rx;
    }

    /// Starts a scan of `cwd` unless one is cached or running.
    pub fn request(&mut self, cwd: &Path) {
        self.ready.retain(|k, _| k == cwd);
        self.pending.retain(|k| k == cwd);
        if self.ready.contains_key(cwd) || self.pending.contains(cwd) {
            return;
        }
        let key = cwd.to_path_buf();
        self.pending.insert(key.clone());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let files = scan(&key);
            let _ = tx.send((key, files));
        });
    }

    /// Applies finished scans. Call once per loop turn.
    pub fn poll(&mut self) {
        while let Ok((key, files)) = self.rx.try_recv() {
            if self.pending.remove(&key) {
                self.ready.insert(key, files);
            }
        }
    }

    /// Files of `cwd`; `None` while the scan runs.
    pub fn get(&self, cwd: &Path) -> Option<&[String]> {
        self.ready.get(cwd).map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dragon-files-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(root: &Path, rel: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "secret body").unwrap();
    }

    #[test]
    fn scan_skips_builtin_dirs_and_gitignored_entries() {
        let root = temp("ignore");
        touch(&root, "src/main.rs");
        touch(&root, ".git/HEAD");
        touch(&root, "target/debug/app");
        touch(&root, "node_modules/pkg/index.js");
        touch(&root, "build/out.bin");
        touch(&root, "notes/debug.log");
        touch(&root, "keep.txt");
        touch(&root, "secret.env");
        fs::write(
            root.join(GITIGNORE),
            "# comment\n\nbuild/\n*.log\nsecret.env\n!keep.txt\n",
        )
        .unwrap();
        let found = scan(&root);
        assert_eq!(
            found,
            vec![".gitignore", "keep.txt", "notes/", "src/", "src/main.rs"],
            "built-in skips and .gitignore rules apply; empty dirs stay"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gitignore_simple_rules() {
        let ig = Ignore::parse("foo\nbar/\n*.tmp\n/root.txt\ndocs/guide.md\n");
        assert!(ig.ignores("foo", false));
        assert!(ig.ignores("foo", true));
        assert!(ig.ignores("bar", true));
        assert!(!ig.ignores("bar", false), "dir-only rule");
        assert!(ig.ignores("a.tmp", false));
        assert!(ig.ignores("root.txt", false));
        assert!(!ig.ignores("guide.md", false), "paths are not simple rules");
    }

    #[test]
    fn scan_caps_entries_and_depth() {
        let root = temp("caps");
        for i in 0..20 {
            touch(&root, &format!("f{i:02}.txt"));
        }
        assert_eq!(scan_with(&root, 5, MAX_DEPTH).len(), 5);
        touch(&root, "a/b/c/d.txt");
        let shallow = scan_with(&root, MAX_ENTRIES, 2);
        assert!(shallow.contains(&"a/".to_string()));
        assert!(shallow.contains(&"a/b/".to_string()));
        assert!(
            !shallow.iter().any(|p| p.starts_with("a/b/c")),
            "{shallow:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_uses_forward_slashes_and_trailing_slash_for_dirs() {
        let root = temp("slashes");
        touch(&root, "x/y/z.md");
        let found = scan(&root);
        assert_eq!(found, vec!["x/", "x/y/", "x/y/z.md"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn filter_ranks_name_and_prefix_then_shorter_path() {
        let files: Vec<String> = [
            "docs/app_notes.md",
            "src/app.rs",
            "app.rs",
            "src/lapp/x.rs",
            "other.txt",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            filter(&files, "app"),
            vec!["app.rs", "src/app.rs", "docs/app_notes.md", "src/lapp/x.rs"]
        );
    }

    #[test]
    fn filter_is_case_insensitive_subsequence() {
        let files: Vec<String> = vec!["src/Main.rs".into(), "README.md".into()];
        assert_eq!(filter(&files, "SMR"), vec!["src/Main.rs"]);
        assert!(filter(&files, "zz").is_empty());
    }

    #[test]
    fn filter_empty_query_keeps_all_and_caps_results() {
        let files: Vec<String> = (0..60).map(|i| format!("f{i}.rs")).collect();
        assert_eq!(filter(&files, "").len(), MAX_RESULTS);
        assert_eq!(filter(&files, "f").len(), MAX_RESULTS);
        let some: Vec<String> = vec!["b.rs".into(), "a.rs".into()];
        assert_eq!(filter(&some, ""), vec!["a.rs", "b.rs"]);
    }

    #[test]
    fn menu_rows_insert_files_with_space_and_dirs_without() {
        let rows = menu_rows(&["src/app.rs", "src/"]);
        assert_eq!(rows[0].label, "@src/app.rs");
        assert_eq!(rows[0].insert, "@src/app.rs ");
        assert_eq!(rows[1].insert, "@src/");
    }

    #[test]
    fn cache_scans_off_thread_and_keeps_only_current_cwd() {
        let root = temp("cache");
        touch(&root, "a.txt");
        let other = temp("cache-other");
        let mut cache = FileCache::new();
        cache.request(&root);
        for _ in 0..200 {
            cache.poll();
            if cache.get(&root).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(cache.get(&root).unwrap(), ["a.txt"]);
        cache.request(&other);
        assert!(cache.get(&root).is_none(), "dropped for the new cwd");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&other);
    }
}
