use std::cmp::Reverse;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::event::AgentEvent;
use crate::queue::MessageQueue;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub agent: String,
    pub model: String,
    pub cwd: String,
    pub created_at: u64,
}

pub struct SessionStore {
    root: PathBuf,
}

impl SessionStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn default_root() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("dragon-tui");
        }
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".dragon-tui")
    }

    fn ensure_root(&self) -> io::Result<()> {
        fs::create_dir_all(&self.root)
    }

    fn path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.jsonl"))
    }

    pub fn create(&self, meta: &SessionMeta) -> io::Result<()> {
        self.ensure_root()?;
        let mut file = File::create(self.path(&meta.id))?;
        writeln!(file, "{}", serde_json::to_string(meta)?)?;
        Ok(())
    }

    pub fn append(&self, id: &str, event: &AgentEvent) -> io::Result<()> {
        self.ensure_root()?;
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.path(id))?;
        writeln!(file, "{}", serde_json::to_string(event)?)?;
        Ok(())
    }

    /// Queue sidecar of `id` (feature 071): `.json`, so `list` never mistakes it
    /// for a session.
    fn queue_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.queue.json"))
    }

    /// Saves the queued messages of `id`; an empty queue removes the file.
    pub fn save_queue(&self, id: &str, queue: &MessageQueue) -> io::Result<()> {
        if queue.is_empty() {
            return match fs::remove_file(self.queue_path(id)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        self.ensure_root()?;
        fs::write(self.queue_path(id), queue.to_json())
    }

    /// Queued messages saved for `id`; `None` when there are none.
    pub fn load_queue(&self, id: &str, max: usize) -> Option<MessageQueue> {
        let text = fs::read_to_string(self.queue_path(id)).ok()?;
        MessageQueue::from_json(&text, max).filter(|q| !q.is_empty())
    }

    pub fn load(&self, id: &str) -> io::Result<(SessionMeta, Vec<AgentEvent>)> {
        let file = File::open(self.path(id))?;
        let mut lines = BufReader::new(file).lines();
        let first = lines
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty session file"))??;
        let meta: SessionMeta = serde_json::from_str(&first)?;
        let mut events = Vec::new();
        for line in lines {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            events.push(serde_json::from_str(&line)?);
        }
        Ok((meta, events))
    }

    /// Deletes the JSONL of `id`. Only plain ids (no separators, dots or
    /// drive prefixes) are accepted so nothing outside the root can be hit.
    /// Idempotent: a missing file is Ok.
    pub fn delete(&self, id: &str) -> io::Result<()> {
        let safe = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !safe {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("id de sesion no valido: {id}"),
            ));
        }
        let _ = fs::remove_file(self.queue_path(id));
        match fs::remove_file(self.path(id)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    pub fn list(&self) -> io::Result<Vec<SessionMeta>> {
        self.ensure_root()?;
        let mut metas = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let file = File::open(&path)?;
            if let Some(Ok(line)) = BufReader::new(file).lines().next()
                && let Ok(meta) = serde_json::from_str::<SessionMeta>(&line)
            {
                metas.push(meta);
            }
        }
        metas.sort_by_key(|m| Reverse(m.created_at));
        Ok(metas)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: &str, created_at: u64) -> SessionMeta {
        SessionMeta {
            id: id.into(),
            title: format!("sesion {id}"),
            agent: "strata".into(),
            model: "coder".into(),
            cwd: "/tmp".into(),
            created_at,
        }
    }

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dragon-tui-test-{}-{tag}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp root");
        root
    }

    #[test]
    fn round_trip() {
        let root = temp_root("round-trip");
        let store = SessionStore::new(root.clone());
        let m = meta("s1", 100);

        store.create(&m).expect("create");
        store
            .append("s1", &AgentEvent::Text("hola".into()))
            .expect("append");
        store
            .append("s1", &AgentEvent::Thinking("mmm".into()))
            .expect("append");

        let (loaded, events) = store.load("s1").expect("load");
        assert_eq!(loaded, m);
        assert_eq!(
            events,
            vec![
                AgentEvent::Text("hola".into()),
                AgentEvent::Thinking("mmm".into())
            ]
        );

        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn list_sorted_desc_by_created_at() {
        let root = temp_root("list");
        let store = SessionStore::new(root.clone());

        store.create(&meta("a", 10)).expect("create a");
        store.create(&meta("b", 30)).expect("create b");
        store.create(&meta("c", 20)).expect("create c");

        let metas = store.list().expect("list");
        let ids: Vec<&str> = metas.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c", "a"]);

        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn queue_survives_reopen_and_empty_queue_removes_file() {
        let root = temp_root("queue");
        let store = SessionStore::new(root.clone());
        store.create(&meta("s1", 1)).expect("create");
        let mut q = MessageQueue::new(10);
        q.push("uno", false).unwrap();
        q.push("dos", true).unwrap();
        q.begin_send(true).unwrap();
        store.save_queue("s1", &q).expect("save");
        assert_eq!(store.list().unwrap().len(), 1, "sidecar is not a session");
        let back = SessionStore::new(root.clone())
            .load_queue("s1", 10)
            .expect("load");
        assert_eq!(back.len(), 2);
        assert!(back.in_flight().is_none());
        store
            .save_queue("s1", &MessageQueue::new(10))
            .expect("save");
        assert!(store.load_queue("s1", 10).is_none());
        store.save_queue("s1", &q).expect("save");
        store.delete("s1").expect("delete");
        assert!(store.load_queue("s1", 10).is_none(), "delete removes it");
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn delete_removes_file_and_is_idempotent() {
        let root = temp_root("delete");
        let store = SessionStore::new(root.clone());
        store.create(&meta("s1", 1)).expect("create");
        store.delete("s1").expect("delete");
        assert!(!root.join("s1.jsonl").exists());
        store.delete("s1").expect("second delete is ok");
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn delete_outside_root_is_rejected() {
        let root = temp_root("delete-escape");
        let outside = root.join("victim.jsonl");
        fs::write(&outside, "x").expect("write");
        let inner = root.join("inner");
        let store = SessionStore::new(inner.clone());
        for bad in ["../victim", "..\\victim", "a/b", "", "C:x", "."] {
            assert!(store.delete(bad).is_err(), "{bad}");
        }
        assert!(outside.exists());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn append_is_incremental() {
        let root = temp_root("incremental");
        let store = SessionStore::new(root.clone());

        store.create(&meta("s1", 100)).expect("create");
        let path = root.join("s1.jsonl");
        let size_after_create = fs::metadata(&path).expect("stat").len();

        store
            .append("s1", &AgentEvent::Text("uno".into()))
            .expect("append 1");
        let size_after_first = fs::metadata(&path).expect("stat").len();
        assert!(size_after_first > size_after_create);

        store
            .append("s1", &AgentEvent::Text("dos".into()))
            .expect("append 2");
        let size_after_second = fs::metadata(&path).expect("stat").len();
        assert!(size_after_second > size_after_first);

        let content = fs::read_to_string(&path).expect("read");
        assert_eq!(content.lines().count(), 3);

        let (_, events) = store.load("s1").expect("load");
        assert_eq!(events.len(), 2);

        fs::remove_dir_all(&root).expect("cleanup");
    }
}
