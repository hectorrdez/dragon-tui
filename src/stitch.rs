//! Stitch screen links and thumbnails found in chat messages.
//!
//! Detection is pure text work. Loading goes through an injected
//! [`ImageSource`] and [`Decode`] closure, so tests never touch the network
//! or query the terminal. Rendering uses ratatui-image when the terminal
//! supports images, otherwise a bordered box with the title and link.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, StatefulWidget};
use ratatui_image::StatefulImage;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;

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

/// Where thumbnail bytes come from. Implementations must not block the UI
/// for long; the real one reads a local directory.
pub trait ImageSource {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbState<I> {
    Pending,
    Loaded(I),
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumbnail<I> {
    pub reference: StitchRef,
    pub state: ThumbState<I>,
}

/// Thumbnails keyed by [`StitchRef::key`]. Each entry loads at most once:
/// `Loaded` and `Failed` are final.
pub struct ThumbCache<I> {
    entries: HashMap<String, Thumbnail<I>>,
}

impl<I> Default for ThumbCache<I> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}

impl<I> ThumbCache<I> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, r: &StitchRef) -> Option<&Thumbnail<I>> {
        self.entries.get(&r.key())
    }

    pub fn get_mut(&mut self, r: &StitchRef) -> Option<&mut Thumbnail<I>> {
        self.entries.get_mut(&r.key())
    }

    /// Inserts `Pending` for `r` if missing, then fetches and decodes it
    /// when still `Pending`. Anything else (`Loaded`, `Failed`) is left alone.
    pub fn load(
        &mut self,
        r: &StitchRef,
        source: &dyn ImageSource,
        decode: impl FnOnce(&[u8]) -> Option<I>,
    ) {
        let entry = self.entries.entry(r.key()).or_insert_with(|| Thumbnail {
            reference: r.clone(),
            state: ThumbState::Pending,
        });
        if !matches!(entry.state, ThumbState::Pending) {
            return;
        }
        entry.state = match source.fetch(r).and_then(|bytes| decode(&bytes)) {
            Some(image) => ThumbState::Loaded(image),
            None => ThumbState::Failed,
        };
    }
}

/// A decoded image that can draw itself into a buffer area.
pub trait ThumbImage {
    fn draw(&mut self, area: Rect, buf: &mut Buffer);
}

impl ThumbImage for StatefulProtocol {
    fn draw(&mut self, area: Rect, buf: &mut Buffer) {
        StatefulImage::<StatefulProtocol>::default().render(area, buf, self);
    }
}

/// How the terminal shows images. `Native` carries the picker used to
/// build protocols; `None` means text fallback only.
pub enum ImageSupport {
    Native(Picker),
    None,
}

/// Draws a thumbnail: the image when supported and loaded, otherwise the
/// bordered fallback box with the title and link.
pub fn render_thumbnail<I: ThumbImage>(
    frame: &mut Frame,
    area: Rect,
    thumb: &mut Thumbnail<I>,
    support: &ImageSupport,
) {
    match (support, &mut thumb.state) {
        (ImageSupport::Native(_), ThumbState::Loaded(image)) => {
            image.draw(area, frame.buffer_mut());
        }
        _ => render_fallback(frame, area, &thumb.reference),
    }
}

fn render_fallback(frame: &mut Frame, area: Rect, r: &StitchRef) {
    let inner_width = area.width.saturating_sub(2) as usize;
    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .title(Line::from(truncate(&r.title(), inner_width)))
        .title_style(Style::new().fg(theme::TEXT))
        .border_style(Style::new().fg(theme::border_color(false)))
        .style(Style::new().bg(theme::PANEL_BG).fg(theme::TEXT));
    let shown = r.link.clone().or_else(|| r.id.clone()).unwrap_or_default();
    let line = Line::from(Span::styled(
        truncate(&shown, inner_width),
        Style::new().fg(theme::TEXT_SECONDARY),
    ));
    frame.render_widget(Paragraph::new(line).block(block), area);
}

/// Cuts `text` to `width` characters, ending with `…` when shortened.
fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::cell::Cell;

    const ID: &str = "7b29f9118529466283748adc659fbfd4";
    const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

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
    fn fallback_box_shows_title_and_link() {
        let mut thumb: Thumbnail<FakeImage> = Thumbnail {
            reference: StitchRef {
                kind: RefKind::Screen,
                id: Some(ID.to_string()),
                link: Some(format!("https://stitch.withgoogle.com/screens/{ID}")),
            },
            state: ThumbState::Loaded(FakeImage),
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 4)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_thumbnail(frame, area, &mut thumb, &ImageSupport::None);
            })
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains(&format!("Pantalla de Stitch {ID}")), "{text}");
        assert!(
            text.contains(&format!("https://stitch.withgoogle.com/screens/{ID}")),
            "{text}"
        );
        assert!(!text.contains("IMG"));
    }

    #[test]
    fn fallback_truncates_to_box_width() {
        let mut thumb: Thumbnail<FakeImage> = Thumbnail {
            reference: StitchRef {
                kind: RefKind::Screen,
                id: Some(ID.to_string()),
                link: None,
            },
            state: ThumbState::Pending,
        };
        let mut terminal = Terminal::new(TestBackend::new(20, 3)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_thumbnail(frame, area, &mut thumb, &ImageSupport::None);
            })
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains('…'), "{text}");
        assert!(!text.contains(ID));
    }

    #[test]
    fn image_is_drawn_when_terminal_supports_it() {
        let mut thumb = Thumbnail {
            reference: StitchRef {
                kind: RefKind::Screen,
                id: Some(ID.to_string()),
                link: None,
            },
            state: ThumbState::Loaded(FakeImage),
        };
        let mut terminal = Terminal::new(TestBackend::new(20, 3)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                let support = ImageSupport::Native(Picker::halfblocks());
                render_thumbnail(frame, area, &mut thumb, &support);
            })
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("IMG"), "{text}");
        assert!(!text.contains("Pantalla"));
    }

    #[test]
    fn cache_moves_pending_to_loaded_and_stops_refetching() {
        let source = FakeSource::new(Some(PNG_MAGIC.to_vec()));
        let r = screen_ref();
        let mut cache = ThumbCache::new();
        assert!(cache.get(&r).is_none());

        cache.load(&r, &source, decode_png);
        assert!(matches!(
            cache.get(&r).unwrap().state,
            ThumbState::Loaded(_)
        ));

        cache.load(&r, &source, decode_png);
        assert_eq!(source.calls.get(), 1);
    }

    #[test]
    fn cache_marks_missing_or_undecodable_as_failed() {
        let r = screen_ref();

        let missing = FakeSource::new(None);
        let mut cache = ThumbCache::new();
        cache.load(&r, &missing, decode_png);
        assert_eq!(cache.get(&r).unwrap().state, ThumbState::Failed);

        let garbage = FakeSource::new(Some(b"not an image".to_vec()));
        let mut cache = ThumbCache::new();
        cache.load(&r, &garbage, decode_png);
        assert_eq!(cache.get(&r).unwrap().state, ThumbState::Failed);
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

    #[derive(Debug, PartialEq, Eq)]
    struct FakeImage;

    impl ThumbImage for FakeImage {
        fn draw(&mut self, area: Rect, buf: &mut Buffer) {
            buf.set_string(area.x, area.y, "IMG", Style::default());
        }
    }

    /// Serves fixed bytes and counts calls. No I/O.
    struct FakeSource {
        bytes: Option<Vec<u8>>,
        calls: Cell<usize>,
    }

    impl FakeSource {
        fn new(bytes: Option<Vec<u8>>) -> Self {
            Self {
                bytes,
                calls: Cell::new(0),
            }
        }
    }

    impl ImageSource for FakeSource {
        fn fetch(&self, _r: &StitchRef) -> Option<Vec<u8>> {
            self.calls.set(self.calls.get() + 1);
            self.bytes.clone()
        }
    }

    fn decode_png(bytes: &[u8]) -> Option<FakeImage> {
        bytes.starts_with(PNG_MAGIC).then_some(FakeImage)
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
