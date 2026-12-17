//! Stitch screen links and thumbnails found in chat messages.
//!
//! Detection is pure text work. Loading goes through an injected
//! [`ImageSource`] and [`Decode`] closure, so tests never touch the network
//! or query the terminal. Rendering uses ratatui-image when the terminal
//! supports images, otherwise a bordered box with the title and link.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use image::DynamicImage;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, StatefulWidget};
use ratatui_image::StatefulImage;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme;

const HOSTS: [&str; 2] = ["stitch.withgoogle.com", "stitch.google.com"];
const SCHEMES: [&str; 2] = ["https://", "http://"];
/// Characters that end a URL inside free text.
const URL_END: &str = "<>\"'`)]}";
/// Trailing punctuation that belongs to the sentence, not the URL.
const URL_TRAIL: &str = ".,;:!?";
/// Separators allowed between a keyword (`screen`, `projects/`...) and an id.
const KEYWORD_SEP: &str = "/:=#\"'`( ";

/// What a Stitch reference points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Screen,
    Project,
    /// A Stitch link whose path has no screen or project id.
    Link,
}

/// A Stitch screen, project or link found in text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StitchRef {
    pub kind: RefKind,
    pub id: Option<String>,
    /// Full URL when the reference came from a link; `None` for bare ids.
    pub link: Option<String>,
}

impl StitchRef {
    /// Dedupe and cache key: the id when known, otherwise the link.
    pub fn key(&self) -> String {
        match (&self.id, &self.link) {
            (Some(id), _) => id.clone(),
            (None, Some(link)) => link.clone(),
            (None, None) => String::new(),
        }
    }

    /// Human title for the fallback box.
    pub fn title(&self) -> String {
        let label = match self.kind {
            RefKind::Screen => "Pantalla de Stitch",
            RefKind::Project => "Proyecto de Stitch",
            RefKind::Link => "Enlace de Stitch",
        };
        match &self.id {
            Some(id) => format!("{label} {id}"),
            None => label.to_string(),
        }
    }
}

/// Finds Stitch links and bare 32-hex ids in `text`, in order of appearance,
/// without duplicates (same id or same link).
pub fn extract_refs(text: &str) -> Vec<StitchRef> {
    let lower = text.to_ascii_lowercase();
    let mut found: Vec<(usize, StitchRef)> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();

    for (start, end) in link_spans(&lower) {
        spans.push((start, end));
        let link = &text[start..end];
        let (kind, id) = parse_link(link);
        found.push((
            start,
            StitchRef {
                kind,
                id,
                link: Some(link.to_string()),
            },
        ));
    }

    for (start, end) in hex_runs(&lower) {
        if spans.iter().any(|&(s, e)| start >= s && start < e) {
            continue;
        }
        let Some(kind) = keyword_kind(&lower[..start]) else {
            continue;
        };
        found.push((
            start,
            StitchRef {
                kind,
                id: Some(text[start..end].to_string()),
                link: None,
            },
        ));
    }

    found.sort_by_key(|(pos, _)| *pos);
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (_, r) in found {
        let key = r.key();
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(r);
    }
    out
}

/// Byte ranges of `lower` that look like Stitch URLs.
fn link_spans(lower: &str) -> Vec<(usize, usize)> {
    let mut starts: Vec<usize> = Vec::new();
    for scheme in SCHEMES {
        for host in HOSTS {
            let pattern = format!("{scheme}{host}");
            starts.extend(lower.match_indices(&pattern).map(|(i, _)| i));
        }
    }
    starts.sort_unstable();

    let mut spans: Vec<(usize, usize)> = Vec::new();
    for start in starts {
        if spans.last().is_some_and(|&(_, e)| start < e) {
            continue;
        }
        let rest = &lower[start..];
        let mut end = start
            + rest
                .find(|c: char| c.is_whitespace() || URL_END.contains(c))
                .unwrap_or(rest.len());
        while end > start && URL_TRAIL.contains(lower.as_bytes()[end - 1] as char) {
            end -= 1;
        }
        spans.push((start, end));
    }
    spans
}

/// Kind and id from a Stitch URL (`.../screens/<id>`, `.../projects/<id>`).
fn parse_link(link: &str) -> (RefKind, Option<String>) {
    let after_scheme = link.split_once("://").map_or(link, |(_, rest)| rest);
    let path = after_scheme.split_once('/').map_or("", |(_, path)| path);
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    for (i, segment) in segments.iter().enumerate() {
        let kind = match segment.to_ascii_lowercase().as_str() {
            "screens" => RefKind::Screen,
            "projects" => RefKind::Project,
            _ => continue,
        };
        let id = segments.get(i + 1).map(|s| s.to_string());
        return (kind, id);
    }
    (RefKind::Link, None)
}

/// Byte ranges of standalone 32-character hex runs.
fn hex_runs(lower: &str) -> Vec<(usize, usize)> {
    let bytes = lower.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if bytes[i].is_ascii_hexdigit() && at_boundary {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            let closed = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
            if j - i == 32 && closed {
                out.push((i, j));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Kind implied by the word right before a bare id, if any.
fn keyword_kind(before: &str) -> Option<RefKind> {
    let trimmed = before.trim_end_matches(|c: char| c.is_whitespace() || KEYWORD_SEP.contains(c));
    if trimmed.ends_with("screens") || trimmed.ends_with("screen") {
        Some(RefKind::Screen)
    } else if trimmed.ends_with("projects") || trimmed.ends_with("project") {
        Some(RefKind::Project)
    } else {
        None
    }
}

/// Where thumbnail bytes come from. Runs on a worker thread, so it must be
/// `Send + Sync`. The real one reads a local directory.
pub trait ImageSource: Send + Sync {
    fn fetch(&self, r: &StitchRef) -> Option<Vec<u8>>;
}

/// Reads `<dir>/<id>.png`. References without an id have no file.
pub struct DirSource(pub PathBuf);

impl ImageSource for DirSource {
    fn fetch(&self, r: &StitchRef) -> Option<Vec<u8>> {
        let id = r.id.as_ref()?;
        fs::read(self.0.join(format!("{id}.png"))).ok()
    }
}

/// Decodes encoded image bytes (PNG or JPEG). Anything else is `None`.
pub fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    image::load_from_memory(bytes).ok()
}

/// Load state of one thumbnail. `Loaded` and `Failed` are final.
#[derive(Debug, Clone)]
pub enum ThumbState {
    /// Fetch and decode are running on a worker thread.
    Pending,
    Loaded(DynamicImage),
    Failed,
}

pub struct Thumbnail {
    pub reference: StitchRef,
    pub state: ThumbState,
    /// Terminal protocol, built from the loaded image on first draw.
    protocol: Option<StatefulProtocol>,
}

/// Result sent back by a worker: cache key and the decoded image, if any.
type Done = (String, Option<DynamicImage>);

/// Thumbnails keyed by [`StitchRef::key`]. Each key loads at most once.
/// Loading happens on worker threads; call [`ThumbCache::poll`] from the UI
/// loop to pick up finished loads.
pub struct ThumbCache {
    entries: HashMap<String, Thumbnail>,
    done_tx: Sender<Done>,
    done_rx: Receiver<Done>,
}

impl Default for ThumbCache {
    fn default() -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        Self {
            entries: HashMap::new(),
            done_tx,
            done_rx,
        }
    }
}

impl ThumbCache {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn get(&self, r: &StitchRef) -> Option<&Thumbnail> {
        self.entries.get(&r.key())
    }

    pub fn get_mut(&mut self, r: &StitchRef) -> Option<&mut Thumbnail> {
        self.entries.get_mut(&r.key())
    }

    /// Starts loading `r` on a worker thread unless it is already cached.
    /// Returns at once; the entry is `Pending` until [`Self::poll`] receives
    /// the result.
    pub fn request(&mut self, r: &StitchRef, source: Arc<dyn ImageSource>) {
        let key = r.key();
        if self.entries.contains_key(&key) {
            return;
        }
        self.entries.insert(
            key.clone(),
            Thumbnail {
                reference: r.clone(),
                state: ThumbState::Pending,
                protocol: None,
            },
        );
        let reference = r.clone();
        let tx = self.done_tx.clone();
        thread::spawn(move || {
            let image = source.fetch(&reference).and_then(|bytes| decode(&bytes));
            // The receiver only disappears with the cache; nothing to report then.
            let _ = tx.send((key, image));
        });
    }

    /// Applies finished background loads. Returns how many entries changed.
    pub fn poll(&mut self) -> usize {
        let mut changed = 0;
        while let Ok((key, image)) = self.done_rx.try_recv() {
            let Some(thumb) = self.entries.get_mut(&key) else {
                continue;
            };
            if matches!(thumb.state, ThumbState::Pending) {
                thumb.state = match image {
                    Some(image) => ThumbState::Loaded(image),
                    None => ThumbState::Failed,
                };
                changed += 1;
            }
        }
        changed
    }
}

/// How the terminal shows images. `Native` carries the picker used to
/// build protocols; `None` means text fallback only.
pub enum ImageSupport {
    Native(Picker),
    None,
}

/// Draws a thumbnail: the image when the terminal supports it and the load
/// finished, otherwise the bordered fallback box with title and status/link.
pub fn render_thumbnail(
    frame: &mut Frame,
    area: Rect,
    thumb: &mut Thumbnail,
    support: &ImageSupport,
) {
    if let (ImageSupport::Native(picker), ThumbState::Loaded(image)) = (support, &thumb.state) {
        let protocol = thumb
            .protocol
            .get_or_insert_with(|| picker.new_resize_protocol(image.clone()));
        StatefulImage::<StatefulProtocol>::default().render(area, frame.buffer_mut(), protocol);
        return;
    }
    render_fallback(frame, area, &thumb.reference, &thumb.state);
}

fn render_fallback(frame: &mut Frame, area: Rect, r: &StitchRef, state: &ThumbState) {
    let inner_width = area.width.saturating_sub(2) as usize;
    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .title(Line::from(truncate(&r.title(), inner_width)))
        .title_style(Style::new().fg(theme::TEXT))
        .border_style(Style::new().fg(theme::border_color(false)))
        .style(Style::new().bg(theme::PANEL_BG).fg(theme::TEXT));
    let shown = match state {
        ThumbState::Pending => "Cargando…".to_string(),
        ThumbState::Failed => "Miniatura no disponible".to_string(),
        ThumbState::Loaded(_) => r.link.clone().or_else(|| r.id.clone()).unwrap_or_default(),
    };
    let line = Line::from(Span::styled(
        truncate(&shown, inner_width),
        Style::new().fg(theme::TEXT_SECONDARY),
    ));
    frame.render_widget(Paragraph::new(line).block(block), area);
}

/// Cuts `text` to `width` terminal columns, ending with `…` when shortened.
/// Wide characters count as two columns and are never split.
fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let budget = width - 1;
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    const ID: &str = "7b29f9118529466283748adc659fbfd4";

    fn ids(text: &str) -> Vec<Option<String>> {
        extract_refs(text).into_iter().map(|r| r.id).collect()
    }

    #[test]
    fn link_with_screens_path_yields_screen_id() {
        let text = format!("mira https://stitch.withgoogle.com/screens/{ID} ya");
        let refs = extract_refs(&text);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].kind, RefKind::Screen);
        assert_eq!(refs[0].id.as_deref(), Some(ID));
        assert_eq!(
            refs[0].link.as_deref(),
            Some(format!("https://stitch.withgoogle.com/screens/{ID}").as_str())
        );
    }

    #[test]
    fn link_on_google_host_with_query_strips_query_and_punctuation() {
        let text = "ver (https://stitch.google.com/projects/8170579946139697660?x=1).";
        let refs = extract_refs(text);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].kind, RefKind::Project);
        assert_eq!(refs[0].id.as_deref(), Some("8170579946139697660"));
        assert_eq!(
            refs[0].link.as_deref(),
            Some("https://stitch.google.com/projects/8170579946139697660?x=1")
        );
    }

    #[test]
    fn link_without_known_path_is_plain_link() {
        let refs = extract_refs("https://stitch.google.com/");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].kind, RefKind::Link);
        assert_eq!(refs[0].id, None);
    }

    #[test]
    fn other_hosts_are_not_stitch_links() {
        assert!(extract_refs("https://example.com/screens/x").is_empty());
        let refs = extract_refs(&format!("https://example.com/screens/{ID}"));
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].link, None);
    }

    #[test]
    fn bare_id_after_keyword_is_detected() {
        assert_eq!(ids(&format!("screen {ID}")), vec![Some(ID.to_string())]);
        assert_eq!(ids(&format!("screens/{ID}")), vec![Some(ID.to_string())]);
        assert_eq!(ids(&format!("projects/{ID}")), vec![Some(ID.to_string())]);
        let refs = extract_refs(&format!("projects/{ID}"));
        assert_eq!(refs[0].kind, RefKind::Project);
        assert_eq!(refs[0].link, None);
    }

    #[test]
    fn hex_without_keyword_or_wrong_length_is_ignored() {
        assert!(extract_refs(&format!("hash {ID}")).is_empty());
        assert!(extract_refs("screen 7b29f911852946628374").is_empty());
        assert!(extract_refs(&format!("screen {ID}0")).is_empty());
    }

    #[test]
    fn plain_text_yields_nothing() {
        assert!(extract_refs("hola, ¿qué tal? sin enlaces").is_empty());
        assert!(extract_refs("").is_empty());
    }

    #[test]
    fn duplicates_are_removed_and_order_kept() {
        let other = "0123456789abcdef0123456789abcdef";
        let text = format!(
            "screen {other} y https://stitch.withgoogle.com/screens/{ID} \
             luego screen {ID} y https://stitch.withgoogle.com/screens/{other}"
        );
        assert_eq!(
            ids(&text),
            vec![Some(other.to_string()), Some(ID.to_string())]
        );
    }

    #[test]
    fn decode_accepts_real_png_and_rejects_garbage() {
        let image = decode(&png_bytes(3, 2)).expect("png decodes");
        assert_eq!((image.width(), image.height()), (3, 2));
        assert!(decode(b"not an image").is_none());
    }

    #[test]
    fn cache_goes_pending_then_loaded_and_fetches_once() {
        let fetches = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(CountingSource {
            bytes: Some(png_bytes(4, 4)),
            fetches: fetches.clone(),
        });
        let r = screen_ref();
        let mut cache = ThumbCache::new();
        assert!(cache.get(&r).is_none());

        cache.request(&r, source.clone());
        assert!(matches!(cache.get(&r).unwrap().state, ThumbState::Pending));

        settle(&mut cache, &r);
        assert!(matches!(
            cache.get(&r).unwrap().state,
            ThumbState::Loaded(_)
        ));

        cache.request(&r, source);
        settle(&mut cache, &r);
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cache_marks_missing_or_undecodable_as_failed() {
        let r = screen_ref();

        let mut cache = ThumbCache::new();
        cache.request(&r, Arc::new(CountingSource::new(None)));
        settle(&mut cache, &r);
        assert!(matches!(cache.get(&r).unwrap().state, ThumbState::Failed));

        let mut cache = ThumbCache::new();
        let garbage = CountingSource::new(Some(b"not an image".to_vec()));
        cache.request(&r, Arc::new(garbage));
        settle(&mut cache, &r);
        assert!(matches!(cache.get(&r).unwrap().state, ThumbState::Failed));
    }

    #[test]
    fn poll_without_requests_changes_nothing() {
        let mut cache = ThumbCache::new();
        assert_eq!(cache.poll(), 0);
    }

    #[test]
    fn dir_source_without_id_returns_none() {
        let r = StitchRef {
            kind: RefKind::Link,
            id: None,
            link: Some("https://stitch.google.com/".to_string()),
        };
        assert!(
            DirSource(PathBuf::from("does-not-exist"))
                .fetch(&r)
                .is_none()
        );
    }

    #[test]
    fn fallback_box_shows_title_and_link() {
        let mut thumb = loaded_thumb();
        thumb.reference.link = Some(format!("https://stitch.withgoogle.com/screens/{ID}"));
        let text = draw(&mut thumb, &ImageSupport::None, 100, 4);
        assert!(text.contains(&format!("Pantalla de Stitch {ID}")), "{text}");
        assert!(
            text.contains(&format!("https://stitch.withgoogle.com/screens/{ID}")),
            "{text}"
        );
    }

    #[test]
    fn pending_and_failed_show_status_in_fallback() {
        let mut thumb = pending_thumb();
        let text = draw(
            &mut thumb,
            &ImageSupport::Native(Picker::halfblocks()),
            60,
            4,
        );
        assert!(text.contains("Cargando"), "{text}");

        thumb.state = ThumbState::Failed;
        let text = draw(
            &mut thumb,
            &ImageSupport::Native(Picker::halfblocks()),
            60,
            4,
        );
        assert!(text.contains("no disponible"), "{text}");
    }

    #[test]
    fn fallback_truncates_to_box_width() {
        let mut thumb = pending_thumb();
        let text = draw(&mut thumb, &ImageSupport::None, 20, 3);
        assert!(text.contains('…'), "{text}");
        assert!(!text.contains(ID));
    }

    #[test]
    fn image_is_drawn_when_terminal_supports_it() {
        let mut thumb = loaded_thumb();
        let text = draw(
            &mut thumb,
            &ImageSupport::Native(Picker::halfblocks()),
            20,
            3,
        );
        assert!(!text.contains("Pantalla"), "{text}");
        assert!(text.chars().any(|c| !c.is_whitespace()), "{text}");
        assert!(thumb.protocol.is_some());
    }

    #[test]
    fn truncate_counts_display_columns_not_chars() {
        // "ab" = 2 cols, each CJK char = 2 cols: 4 + 2 chars would be 8 cols.
        let cut = truncate("ab漢字cd", 5);
        assert_eq!(cut, "ab漢…");
        assert_eq!(cut.width(), 5);

        let cut = truncate("漢字漢字", 3);
        assert_eq!(cut, "漢…");
        assert_eq!(cut.width(), 3);

        assert_eq!(truncate("corto", 10), "corto");
        assert_eq!(truncate("largo", 0), "");
    }

    /// Serves fixed bytes and counts fetches. No I/O.
    struct CountingSource {
        bytes: Option<Vec<u8>>,
        fetches: Arc<AtomicUsize>,
    }

    impl CountingSource {
        fn new(bytes: Option<Vec<u8>>) -> Self {
            Self {
                bytes,
                fetches: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl ImageSource for CountingSource {
        fn fetch(&self, _r: &StitchRef) -> Option<Vec<u8>> {
            self.fetches.fetch_add(1, Ordering::SeqCst);
            self.bytes.clone()
        }
    }

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
            width,
            height,
            Rgba([200, 30, 30, 255]),
        ));
        let mut out = Cursor::new(Vec::new());
        image
            .write_to(&mut out, ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    /// Polls the cache until `r` leaves `Pending`. Bounded: panics on timeout.
    fn settle(cache: &mut ThumbCache, r: &StitchRef) {
        for _ in 0..1000 {
            cache.poll();
            if !matches!(cache.get(r).unwrap().state, ThumbState::Pending) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("thumbnail still pending after timeout");
    }

    fn loaded_thumb() -> Thumbnail {
        let image = decode(&png_bytes(4, 4)).expect("png decodes");
        Thumbnail {
            reference: screen_ref(),
            state: ThumbState::Loaded(image),
            protocol: None,
        }
    }

    fn pending_thumb() -> Thumbnail {
        Thumbnail {
            reference: screen_ref(),
            state: ThumbState::Pending,
            protocol: None,
        }
    }

    /// Renders `thumb` into a test terminal and returns the buffer as text.
    fn draw(thumb: &mut Thumbnail, support: &ImageSupport, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_thumbnail(frame, area, thumb, support);
            })
            .unwrap();
        buffer_text(terminal.backend().buffer())
    }

    fn screen_ref() -> StitchRef {
        StitchRef {
            kind: RefKind::Screen,
            id: Some(ID.to_string()),
            link: None,
        }
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let area = buffer.area;
        (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
