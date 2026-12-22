//! Actions of an expanded block (feature 036): Ver, Guardar, Abrir, Copiar.
//!
//! Nothing here executes block content. Files are only read or opened when
//! their resolved path lies inside the session cwd; anything else is limited to
//! content the agent itself produced, which is written to the app temp dir
//! before it is handed to the system opener.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block as UiBlock, Clear, Paragraph, Wrap};

use crate::blocks::{self, Block};
use crate::icons::{self, Icon};
use crate::theme;

/// Biggest file the viewer / save will read.
const MAX_READ: u64 = 2 * 1024 * 1024;
/// Biggest text sent through OSC 52.
const MAX_CLIPBOARD: usize = 75_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    View,
    Save,
    Open,
    Copy,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::View => "Ver",
            Action::Save => "Guardar",
            Action::Open => "Abrir",
            Action::Copy => "Copiar",
        }
    }

    pub fn key(self) -> char {
        match self {
            Action::View => 'v',
            Action::Save => 'g',
            Action::Open => 'o',
            Action::Copy => 'c',
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Action::View => Icon::View,
            Action::Save => Icon::Save,
            Action::Open => Icon::Open,
            Action::Copy => Icon::Copy,
        }
    }

    pub fn from_key(c: char) -> Option<Action> {
        [Action::View, Action::Save, Action::Open, Action::Copy]
            .into_iter()
            .find(|a| a.key() == c.to_ascii_lowercase())
    }
}

// ---------------------------------------------------------------- launcher

/// Side effects outside the process; injectable so tests never open anything.
pub trait Launcher {
    fn open(&self, path: &Path) -> io::Result<()>;
    fn copy_to_clipboard(&self, text: &str) -> bool;
}

/// Program and arguments that open `path`. Arguments are passed separately,
/// never through a shell string.
pub fn open_command(
    path: &Path,
    editor: Option<&str>,
    os: &str,
) -> Result<(String, Vec<String>), String> {
    let target = path.to_string_lossy().into_owned();
    if let Some(editor) = editor.map(str::trim).filter(|e| !e.is_empty()) {
        let mut parts = editor.split_whitespace().map(str::to_string);
        let program = parts.next().unwrap_or_default();
        let mut args: Vec<String> = parts.collect();
        args.push(target);
        return Ok((program, args));
    }
    match os {
        "windows" => {
            // `cmd` re-parses its command line: refuse its metacharacters.
            if target
                .chars()
                .any(|c| "&|<>^%\"".contains(c) || c.is_control())
            {
                return Err("la ruta tiene caracteres no permitidos para abrir".into());
            }
            Ok((
                "cmd".into(),
                vec!["/c".into(), "start".into(), String::new(), target],
            ))
        }
        "macos" => Ok(("open".into(), vec![target])),
        _ => Ok(("xdg-open".into(), vec![target])),
    }
}

pub struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn open(&self, path: &Path) -> io::Result<()> {
        let editor = std::env::var("DRAGON_EDITOR").ok();
        let (program, args) = open_command(path, editor.as_deref(), std::env::consts::OS)
            .map_err(io::Error::other)?;
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        command.spawn().map(|_| ())
    }

    fn copy_to_clipboard(&self, text: &str) -> bool {
        if text.len() > MAX_CLIPBOARD {
            return false;
        }
        let mut out = io::stdout();
        write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()))
            .and_then(|_| out.flush())
            .is_ok()
    }
}

pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// ---------------------------------------------------------------- paths

/// Resolves `raw` against `cwd` and requires the real path to be inside it.
pub fn resolve_in_cwd(cwd: &Path, raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('\0') {
        return Err("ruta vacia o invalida".into());
    }
    let given = Path::new(raw);
    let joined = if given.is_absolute() {
        given.to_path_buf()
    } else {
        cwd.join(given)
    };
    let real = joined
        .canonicalize()
        .map_err(|_| format!("la ruta no existe: {raw}"))?;
    let root = cwd
        .canonicalize()
        .map_err(|_| "el directorio de la sesion no existe".to_string())?;
    if real.starts_with(&root) {
        Ok(real)
    } else {
        Err(format!("ruta fuera del directorio de la sesion: {raw}"))
    }
}

/// File name safe to create on any OS: no separators, control characters,
/// reserved names or trailing dots.
pub fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        return "archivo.txt".into();
    }
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    let cleaned = if reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    };
    cleaned.chars().take(100).collect()
}

fn lang_extension(lang: &str) -> &'static str {
    match lang.to_ascii_lowercase().as_str() {
        "rust" | "rs" => "rs",
        "python" | "py" => "py",
        "javascript" | "js" => "js",
        "typescript" | "ts" => "ts",
        "bash" | "sh" | "shell" | "zsh" => "sh",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yml",
        "html" => "html",
        "css" => "css",
        "markdown" | "md" => "md",
        "c" => "c",
        "cpp" | "c++" => "cpp",
        "go" => "go",
        "java" => "java",
        _ => "txt",
    }
}

pub fn default_download_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .map(|home| PathBuf::from(home).join("Downloads"))
        .unwrap_or_else(std::env::temp_dir)
}

/// Directory where agent content is written before opening it.
pub fn app_temp_dir() -> PathBuf {
    std::env::temp_dir().join("dragon-tui")
}

// ---------------------------------------------------------------- sources

/// What an action operates on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// An existing file inside the session cwd.
    File(PathBuf),
    /// Content the agent wrote itself.
    Content { text: String, name: String },
}

fn content_name(block: &Block) -> String {
    match block {
        Block::Code { lang, .. } => format!("bloque.{}", lang_extension(lang)),
        _ => blocks::path_of(block)
            .map(|p| sanitize_file_name(&p))
            .unwrap_or_else(|| "salida.txt".into()),
    }
}

pub fn source_of(block: &Block, cwd: &Path) -> Option<Source> {
    if let Some(raw) = blocks::path_of(block)
        && let Ok(path) = resolve_in_cwd(cwd, &raw)
        && path.is_file()
    {
        return Some(Source::File(path));
    }
    blocks::agent_content(block).map(|text| Source::Content {
        text,
        name: content_name(block),
    })
}

/// Buttons that apply to `block`; the rest are hidden.
pub fn available(block: &Block, cwd: &Path) -> Vec<Action> {
    let mut out = Vec::new();
    if source_of(block, cwd).is_some() {
        out.extend([Action::View, Action::Save, Action::Open]);
    }
    if blocks::copy_text(block).is_some() {
        out.push(Action::Copy);
    }
    out
}

fn read_limited(path: &Path) -> Result<Vec<u8>, String> {
    let file =
        fs::File::open(path).map_err(|e| format!("no se pudo leer {}: {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(MAX_READ)
        .read_to_end(&mut buf)
        .map_err(|e| format!("no se pudo leer {}: {e}", path.display()))?;
    Ok(buf)
}

// ---------------------------------------------------------------- saving

/// Creates `dir/name`, or `dir/stem (n).ext` when it already exists.
pub fn write_unique(dir: &Path, name: &str, data: &[u8]) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let name = sanitize_file_name(name);
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_str(), ""),
    };
    for n in 0..1000 {
        let candidate = if n == 0 {
            dir.join(&name)
        } else {
            dir.join(format!("{stem} ({n}){ext}"))
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(data)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("demasiados archivos con el mismo nombre"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveStage {
    Dir,
    Overwrite(PathBuf),
}

/// Modal asking where to save; confirms before overwriting.
#[derive(Debug, Clone)]
pub struct SavePrompt {
    pub name: String,
    data: Vec<u8>,
    pub dir: String,
    pub stage: SaveStage,
}

pub enum SaveResult {
    Pending,
    Cancel,
    Done(Result<PathBuf, String>),
}

impl SavePrompt {
    pub fn new(name: &str, data: Vec<u8>, dir: &Path) -> Self {
        Self {
            name: sanitize_file_name(name),
            data,
            dir: dir.to_string_lossy().into_owned(),
            stage: SaveStage::Dir,
        }
    }

    fn done(result: io::Result<PathBuf>) -> SaveResult {
        SaveResult::Done(result.map_err(|e| format!("no se pudo guardar: {e}")))
    }

    /// Pasted text goes to the directory field only (feature 070).
    pub fn paste(&mut self, text: &str) -> bool {
        if matches!(self.stage, SaveStage::Dir) {
            crate::text_input::paste_line(&mut self.dir, text)
        } else {
            false
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SaveResult {
        if let SaveStage::Overwrite(target) = self.stage.clone() {
            return match key.code {
                KeyCode::Char('s' | 'S') => {
                    Self::done(fs::write(&target, &self.data).map(|_| target))
                }
                KeyCode::Enter | KeyCode::Char('n' | 'N') => {
                    let dir = target.parent().unwrap_or(Path::new(".")).to_path_buf();
                    Self::done(write_unique(&dir, &self.name, &self.data))
                }
                KeyCode::Esc => {
                    self.stage = SaveStage::Dir;
                    SaveResult::Pending
                }
                _ => SaveResult::Pending,
            };
        }
        match key.code {
            KeyCode::Esc => SaveResult::Cancel,
            KeyCode::Backspace => {
                self.dir.pop();
                SaveResult::Pending
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.dir.push(c);
                SaveResult::Pending
            }
            KeyCode::Enter => {
                let dir = if self.dir.trim().is_empty() {
                    default_download_dir()
                } else {
                    PathBuf::from(self.dir.trim())
                };
                let target = dir.join(&self.name);
                if target.exists() {
                    self.stage = SaveStage::Overwrite(target);
                    SaveResult::Pending
                } else {
                    Self::done(write_unique(&dir, &self.name, &self.data))
                }
            }
            _ => SaveResult::Pending,
        }
    }
}

pub fn render_save(frame: &mut Frame, area: Rect, prompt: &SavePrompt) {
    let width = area.width.min(70);
    let height = 6.min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let (body, footer) = match &prompt.stage {
        SaveStage::Dir => (
            format!("Carpeta: {}_", prompt.dir),
            "Enter guardar   Esc cancelar".to_string(),
        ),
        SaveStage::Overwrite(path) => (
            format!("Ya existe {}", path.display()),
            "s sobrescribir   Enter/n guardar con otro nombre   Esc volver".to_string(),
        ),
    };
    let lines = vec![
        Line::styled(
            format!("Archivo: {}", prompt.name),
            Style::new().fg(theme::TEXT),
        ),
        Line::styled(
            body,
            Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
        ),
        Line::default(),
        Line::styled(footer, theme::dim()),
    ];
    let title = Line::from(vec![
        Span::styled(
            format!(" {} ", icons::g(Icon::Save)),
            Style::new().fg(theme::ACCENT),
        ),
        Span::styled("Guardar ", Style::new().fg(theme::TEXT)),
    ]);
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            UiBlock::bordered()
                .title(title)
                .border_style(Style::new().fg(theme::ACCENT))
                .style(Style::new().bg(theme::PANEL_BG).fg(theme::TEXT)),
        ),
        popup,
    );
}

// ---------------------------------------------------------------- running

pub struct Ctx<'a> {
    pub cwd: &'a Path,
    pub temp_dir: &'a Path,
    pub launcher: &'a dyn Launcher,
    /// Default target of Guardar; `None` = the user's Downloads folder.
    pub save_dir: Option<&'a Path>,
}

pub enum Outcome {
    View { title: String, text: String },
    Notice(String),
    Save(SavePrompt),
}

fn load(source: &Source) -> Result<(String, Vec<u8>), String> {
    match source {
        Source::File(path) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok((name, read_limited(path)?))
        }
        Source::Content { text, name } => Ok((name.clone(), text.clone().into_bytes())),
    }
}

/// Runs `action` on `block`. Errors are returned as text for a notice.
pub fn run(action: Action, block: &Block, ctx: &Ctx) -> Result<Outcome, String> {
    if action == Action::Copy {
        let text = blocks::copy_text(block).ok_or("nada que copiar")?;
        return Ok(Outcome::Notice(if ctx.launcher.copy_to_clipboard(&text) {
            "copiado al portapapeles".into()
        } else {
            "portapapeles no disponible".into()
        }));
    }
    let source = source_of(block, ctx.cwd).ok_or("este bloque no tiene archivo ni contenido")?;
    match action {
        Action::View => {
            let (name, data) = load(&source)?;
            let title = match &source {
                Source::File(path) => path.display().to_string(),
                Source::Content { .. } => name,
            };
            Ok(Outcome::View {
                title,
                text: String::from_utf8_lossy(&data).into_owned(),
            })
        }
        Action::Save => {
            let (name, data) = load(&source)?;
            let dir = ctx
                .save_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(default_download_dir);
            Ok(Outcome::Save(SavePrompt::new(&name, data, &dir)))
        }
        Action::Open => {
            let path = match &source {
                Source::File(path) => path.clone(),
                Source::Content { text, name } => {
                    write_unique(&ctx.temp_dir.join("blocks"), name, text.as_bytes())
                        .map_err(|e| format!("no se pudo preparar el archivo temporal: {e}"))?
                }
            };
            ctx.launcher
                .open(&path)
                .map_err(|e| format!("no se pudo abrir {}: {e}", path.display()))?;
            Ok(Outcome::Notice(format!("abierto: {}", path.display())))
        }
        Action::Copy => unreachable!("handled above"),
    }
}

#[cfg(test)]
pub mod test_support {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Launcher that records what it was asked to do.
    #[derive(Clone, Default)]
    pub struct FakeLauncher {
        pub opened: Arc<Mutex<Vec<PathBuf>>>,
        pub copied: Arc<Mutex<Vec<String>>>,
    }

    impl Launcher for FakeLauncher {
        fn open(&self, path: &Path) -> io::Result<()> {
            self.opened.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }

        fn copy_to_clipboard(&self, text: &str) -> bool {
            self.copied.lock().unwrap().push(text.to_string());
            true
        }
    }

    pub fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dragon-tui-actions-{}-{tag}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use serde_json::json;

    fn tool(name: &str, args: serde_json::Value) -> Block {
        Block::Tool {
            id: "t".into(),
            name: name.into(),
            args,
            result: None,
        }
    }

    fn ctx<'a>(
        cwd: &'a Path,
        tmp: &'a Path,
        l: &'a FakeLauncher,
        save: Option<&'a Path>,
    ) -> Ctx<'a> {
        Ctx {
            cwd,
            temp_dir: tmp,
            launcher: l,
            save_dir: save,
        }
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn open_command_per_os_and_editor() {
        let p = Path::new("/a b/c.rs");
        let (prog, args) = open_command(p, None, "windows").unwrap();
        assert_eq!(prog, "cmd");
        assert_eq!(&args[..3], ["/c", "start", ""]);
        assert_eq!(open_command(p, None, "linux").unwrap().0, "xdg-open");
        assert_eq!(open_command(p, None, "macos").unwrap().0, "open");
        let (prog, args) = open_command(p, Some("code -r"), "windows").unwrap();
        assert_eq!((prog.as_str(), args[0].as_str()), ("code", "-r"));
        assert_eq!(args.len(), 2);
        assert!(open_command(Path::new("C:/a&calc.txt"), None, "windows").is_err());
    }

    #[test]
    fn sanitize_strips_separators_and_reserved() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_file_name(".."), "archivo.txt");
        assert_eq!(sanitize_file_name(""), "archivo.txt");
        assert_eq!(sanitize_file_name("con.txt"), "_con.txt");
        assert_eq!(sanitize_file_name("name. "), "name");
        assert!(sanitize_file_name(&"x".repeat(300)).len() <= 100);
    }

    #[test]
    fn path_traversal_and_outside_paths_are_rejected() {
        let root = temp_dir("trav");
        let cwd = root.join("proj");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(cwd.join("in.txt"), "x").unwrap();
        fs::write(root.join("out.txt"), "x").unwrap();
        assert!(resolve_in_cwd(&cwd, "in.txt").is_ok());
        assert!(resolve_in_cwd(&cwd, "../out.txt").is_err());
        let abs = root.join("out.txt");
        assert!(resolve_in_cwd(&cwd, abs.to_str().unwrap()).is_err());
        assert!(resolve_in_cwd(&cwd, "missing.txt").is_err());
        assert!(resolve_in_cwd(&cwd, "").is_err());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn buttons_depend_on_what_the_block_has() {
        let root = temp_dir("btn");
        fs::write(root.join("a.txt"), "hola").unwrap();
        let read = tool("Read", json!({"file_path":"a.txt"}));
        assert_eq!(
            available(&read, &root),
            vec![Action::View, Action::Save, Action::Open]
        );
        let bash = tool("Bash", json!({"command":"ls"}));
        assert_eq!(available(&bash, &root), vec![Action::Copy]);
        let missing = tool("Read", json!({"file_path":"nope.txt"}));
        assert!(available(&missing, &root).is_empty());
        let code = Block::Code {
            lang: "rust".into(),
            text: "fn a(){}".into(),
        };
        assert_eq!(available(&code, &root).len(), 4);
        // Outside the cwd: only the agent's own content qualifies.
        let outside = tool("Write", json!({"file_path":"../x.txt","content":"c"}));
        assert!(matches!(
            source_of(&outside, &root),
            Some(Source::Content { .. })
        ));
        let outside_read = tool("Read", json!({"file_path":"../x.txt"}));
        assert!(available(&outside_read, &root).is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn view_reads_file_or_block_content() {
        let root = temp_dir("view");
        fs::write(root.join("a.txt"), "contenido actual").unwrap();
        let l = FakeLauncher::default();
        let c = ctx(&root, &root, &l, None);
        let edit = tool("Edit", json!({"file_path":"a.txt","new_string":"nuevo"}));
        match run(Action::View, &edit, &c).unwrap() {
            Outcome::View { text, .. } => assert_eq!(text, "contenido actual"),
            _ => panic!("expected view"),
        }
        let code = Block::Code {
            lang: "py".into(),
            text: "print(1)".into(),
        };
        match run(Action::View, &code, &c).unwrap() {
            Outcome::View { text, title } => {
                assert_eq!(text, "print(1)");
                assert_eq!(title, "bloque.py");
            }
            _ => panic!("expected view"),
        }
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn open_uses_launcher_and_writes_agent_content_to_temp() {
        let root = temp_dir("open");
        let tmp = temp_dir("open-tmp");
        fs::write(root.join("a.txt"), "x").unwrap();
        let l = FakeLauncher::default();
        let c = ctx(&root, &tmp, &l, None);
        run(
            Action::Open,
            &tool("Read", json!({"file_path":"a.txt"})),
            &c,
        )
        .unwrap();
        let code = Block::Code {
            lang: "rust".into(),
            text: "fn main(){}".into(),
        };
        run(Action::Open, &code, &c).unwrap();
        let opened = l.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 2);
        assert!(opened[0].ends_with("a.txt"));
        assert!(opened[1].starts_with(&tmp), "{opened:?}");
        assert_eq!(fs::read_to_string(&opened[1]).unwrap(), "fn main(){}");
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn copy_goes_through_launcher() {
        let root = temp_dir("copy");
        let l = FakeLauncher::default();
        let c = ctx(&root, &root, &l, None);
        run(
            Action::Copy,
            &tool("Bash", json!({"command":"cargo test"})),
            &c,
        )
        .unwrap();
        assert_eq!(l.copied.lock().unwrap().as_slice(), ["cargo test"]);
        assert!(run(Action::Copy, &tool("Grep", json!({"pattern":"x"})), &c).is_err());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn save_writes_into_target_dir_with_unique_names() {
        let root = temp_dir("save");
        let target = root.join("destino");
        let l = FakeLauncher::default();
        let c = ctx(&root, &root, &l, Some(&target));
        let code = Block::Code {
            lang: "rust".into(),
            text: "fn a(){}".into(),
        };
        let mut paths = Vec::new();
        for i in 0..2 {
            let Outcome::Save(mut prompt) = run(Action::Save, &code, &c).unwrap() else {
                panic!("expected save prompt");
            };
            assert_eq!(prompt.dir, target.to_string_lossy());
            let result = prompt.handle_key(KeyEvent::from(KeyCode::Enter));
            if i == 0 {
                let SaveResult::Done(Ok(path)) = result else {
                    panic!("first save should finish");
                };
                paths.push(path);
            } else {
                // Second time the file exists: ask, then pick a new name.
                assert!(matches!(result, SaveResult::Pending));
                assert!(matches!(prompt.stage, SaveStage::Overwrite(_)));
                let SaveResult::Done(Ok(path)) = prompt.handle_key(KeyEvent::from(KeyCode::Enter))
                else {
                    panic!("should save with a new name");
                };
                paths.push(path);
            }
        }
        assert_eq!(paths[0], target.join("bloque.rs"));
        assert_eq!(paths[1], target.join("bloque (1).rs"));
        assert_eq!(fs::read_to_string(&paths[1]).unwrap(), "fn a(){}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn save_overwrites_only_after_confirmation() {
        let root = temp_dir("over");
        fs::write(root.join("bloque.txt"), "viejo").unwrap();
        let mut prompt = SavePrompt::new("bloque.txt", b"nuevo".to_vec(), &root);
        assert!(matches!(
            prompt.handle_key(KeyEvent::from(KeyCode::Enter)),
            SaveResult::Pending
        ));
        assert_eq!(
            fs::read_to_string(root.join("bloque.txt")).unwrap(),
            "viejo"
        );
        assert!(matches!(
            prompt.handle_key(KeyEvent::from(KeyCode::Esc)),
            SaveResult::Pending
        ));
        assert!(matches!(prompt.stage, SaveStage::Dir));
        prompt.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(
            prompt.handle_key(KeyEvent::from(KeyCode::Char('s'))),
            SaveResult::Done(Ok(_))
        ));
        assert_eq!(
            fs::read_to_string(root.join("bloque.txt")).unwrap(),
            "nuevo"
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn save_name_never_escapes_target_dir() {
        let root = temp_dir("esc");
        let target = root.join("t");
        let mut prompt = SavePrompt::new("../../evil.txt", b"x".to_vec(), &target);
        let SaveResult::Done(Ok(path)) = prompt.handle_key(KeyEvent::from(KeyCode::Enter)) else {
            panic!("save failed");
        };
        assert_eq!(path, target.join("evil.txt"));
        assert!(!root.join("evil.txt").exists());
        fs::remove_dir_all(&root).ok();
    }
}
