//! A single read-only selection buffer across Markdown blocks. Keep byte
//! ranges alongside the displayed text so copying never includes fences.
use iced::advanced::text::{
    self, Editor, Highlighter, editor, highlighter::Format,
};
use iced::widget::{
    markdown::{self, Item},
    text_editor,
};
use iced::{Font, Rectangle, Size, Theme};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    path::PathBuf,
    sync::{Arc, LazyLock},
};

type Run = (Range<usize>, Format<Font>);
type Lines = Arc<Vec<Vec<Run>>>;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Target {
    Web(String),
    File(PathBuf, usize, usize),
}

impl Target {
    fn parse(value: &str) -> Option<Self> {
        let url = url::Url::parse(value).ok()?;
        match url.scheme() {
            "https" | "http" => Some(Self::Web(url.into())),
            "file" if url.host().is_none() && !url.path().starts_with("//") => {
                let path = url.to_file_path().ok()?;
                if !path.is_absolute() {
                    return None;
                }
                // gopls uses #line,column. Also accept #Lline and #LlineCcolumn.
                let fragment = url.fragment().unwrap_or_default();
                let (line, column) = if fragment.is_empty() {
                    (0, 0)
                } else {
                    let start =
                        fragment.split('-').next()?.trim_start_matches('L');
                    let (row, col) = start
                        .split_once([',', 'C', ':'])
                        .unwrap_or((start, "1"));
                    (
                        row.parse::<u32>().ok()?.checked_sub(1)? as usize,
                        col.parse::<u32>().ok()?.checked_sub(1)? as usize,
                    )
                };
                Some(Self::File(path, line, column))
            }
            _ => None,
        }
    }
}

pub(super) struct Link {
    line: usize,
    columns: Range<usize>,
    pub target: Target,
    pub regions: RefCell<Vec<Rectangle>>,
}

#[derive(Default)]
pub(super) struct Hover {
    pub content: text_editor::Content,
    pub lines: Lines,
    pub plain: String,
    pub links: Vec<Link>,
    metrics: Cell<Option<(Font, f32, f32, f32)>>,
    #[cfg(test)]
    pub opened: Cell<Option<String>>,
    pub copied_at: Option<iced::time::Instant>,
    pub menu_hovered: bool,
    pub scroll: super::hover_scroll::ScrollState,
}

impl Hover {
    // Use the same shaped glyphs and wrap settings as the selectable editor.
    // Measuring selections in a separate editor leaves the user's selection intact.
    pub fn layout_links(&self, font: Font, size: f32, height: f32, width: f32) {
        let key = Some((font, size, height, width));
        if self.links.is_empty() || self.metrics.replace(key) == key {
            return;
        }
        let mut editor =
            <iced::Renderer as text::Renderer>::Editor::with_text(&self.plain);
        let mut highlights = Highlights::new(&self.lines);
        editor.update(
            Size::new(width, f32::INFINITY),
            font,
            size.into(),
            text::LineHeight::Absolute(height.into()),
            text::Wrapping::WordOrGlyph,
            &mut highlights,
        );
        editor.highlight(font, &mut highlights, |run| *run);
        for link in &self.links {
            let position =
                |column| editor::Position { line: link.line, column };
            editor.move_to(editor::Cursor {
                position: position(link.columns.start),
                selection: Some(position(link.columns.end)),
            });
            if let editor::Selection::Range(regions) = editor.selection() {
                link.regions.replace(regions);
            }
        }
    }

    pub fn open_web(&self, url: &str) {
        let url = url.to_owned();
        #[cfg(test)]
        self.opened.set(Some(url));
        #[cfg(not(test))]
        let _ = std::thread::Builder::new().spawn(move || {
            if webbrowser::open(&url).is_err() {
                eprintln!(
                    "Could not open LSP documentation in the default browser"
                );
            }
        });
    }

    pub fn new(items: &[Item], source: &str) -> Self {
        let mut builder = Builder::default();
        // Iced keeps table cells private. Preserve the complete source in
        // this case instead of omitting rows from the selectable text.
        if !builder.blocks(items) || builder.text.is_empty() {
            builder = Builder::default();
            builder.push(source.trim(), Format::default());
        }
        Self {
            content: text_editor::Content::with_text(&builder.text),
            lines: Arc::new(builder.lines),
            plain: builder.text,
            links: builder.links,
            ..Self::default()
        }
    }
}

#[derive(Default)]
struct Builder {
    text: String,
    lines: Vec<Vec<Run>>,
    column: usize,
    links: Vec<Link>,
}

impl Builder {
    fn push(&mut self, value: &str, format: Format<Font>) {
        // As in the canvas, use proportional fallback for Unicode. Some
        // monospace fallbacks give each CJK glyph an entire wrapped row.
        if let Some(font) = format.font
            && font.family == iced::font::Family::Monospace
            && !value.is_ascii()
        {
            for (text, ascii) in
                crate::canvas_editor::render::text::font_runs(value)
            {
                let mut run = format;
                if !ascii {
                    run.font =
                        Some(Font { family: Font::DEFAULT.family, ..font });
                }
                self.push_run(text, run);
            }
        } else {
            self.push_run(value, format);
        }
    }

    fn push_run(&mut self, value: &str, format: Format<Font>) {
        for (i, part) in value.split('\n').enumerate() {
            if i > 0 {
                self.text.push('\n');
                self.column = 0;
            }
            if i > 0 || self.lines.is_empty() {
                self.lines.push(Vec::new());
            }
            if !part.is_empty() {
                let end = self.column + part.len();
                if let Some(line) = self.lines.last_mut() {
                    line.push((self.column..end, format));
                }
                self.column = end;
                self.text.push_str(part);
            }
        }
    }

    fn push_prose(
        &mut self,
        text: &str,
        format: Format<Font>,
        color: iced::Color,
    ) {
        static WEB: LazyLock<Result<regex::Regex, regex::Error>> =
            LazyLock::new(|| {
                regex::Regex::new(
                    r#"(?i)\bhttps?://[^\s<>"'`，。！？；：、（）]+"#,
                )
            });
        let Ok(web) = &*WEB else {
            self.push(text, format);
            return;
        };
        let mut offset = 0;
        for found in web.find_iter(text) {
            let value = found
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', '!', '?', ']', '}']);
            let value = if value.ends_with(')')
                && value.matches(')').count() > value.matches('(').count()
            {
                &value[..value.len() - 1]
            } else {
                value
            };
            if let Some(target @ Target::Web(_)) = Target::parse(value) {
                self.push(&text[offset..found.start()], format);
                self.push_link(
                    value,
                    Format { color: Some(color), ..format },
                    target,
                );
                offset = found.start() + value.len();
            }
        }
        self.push(&text[offset..], format);
    }

    fn push_link(&mut self, label: &str, format: Format<Font>, target: Target) {
        let first = self.lines.len().saturating_sub(1);
        let start = self.column;
        self.push(label, format);
        for line in first..self.lines.len() {
            let begin = if line == first { start } else { 0 };
            if let Some((range, _)) = self.lines[line].last()
                && range.end > begin
            {
                // gopls splits one link into inline code and plain text.
                if let Some(previous) = self.links.last_mut()
                    && previous.line == line
                    && previous.columns.end == begin
                    && previous.target == target
                {
                    previous.columns.end = range.end;
                    continue;
                }
                self.links.push(Link {
                    line,
                    columns: begin..range.end,
                    target: target.clone(),
                    regions: RefCell::default(),
                });
            }
        }
    }

    fn spans(&mut self, text: &markdown::Text, code: bool) {
        let style = markdown::Style::from(Theme::Dark);
        // Markdown can split an escaped colon (https\://) across text spans.
        // Join adjacent prose after decoding, keeping explicit links and code separate.
        let mut prose = String::new();
        let mut prose_font = Font::DEFAULT;
        for span in text.spans(style).iter() {
            let mut font = span.font.unwrap_or_default();
            if code {
                font.family = iced::font::Family::Monospace;
            }
            let color = if code {
                span.color
            } else if span.link.is_some() || span.highlight.is_some() {
                Some(style.link_color)
            } else {
                None
            };
            let plain =
                !code && span.link.is_none() && span.highlight.is_none();
            if !prose.is_empty() && (!plain || prose_font != font) {
                self.push_prose(
                    &prose,
                    Format { color: None, font: Some(prose_font) },
                    style.link_color,
                );
                prose.clear();
            }
            if plain {
                prose_font = font;
                prose.push_str(&span.text);
                continue;
            }
            let format = Format { color, font: Some(font) };
            if !code
                && let Some(target) =
                    span.link.as_deref().and_then(Target::parse)
            {
                self.push_link(&span.text, format, target);
            } else {
                self.push(&span.text, format);
            }
        }
        if !prose.is_empty() {
            self.push_prose(
                &prose,
                Format { color: None, font: Some(prose_font) },
                style.link_color,
            );
        }
    }

    fn blocks(&mut self, items: &[Item]) -> bool {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.push("\n", Format::default());
            }
            match item {
                Item::Paragraph(t)
                | Item::Heading(_, t)
                | Item::Image { alt: t, .. } => self.spans(t, false),
                Item::CodeBlock { lines, code, .. } => {
                    if lines.is_empty() {
                        self.push(
                            code.trim_end_matches('\n'),
                            Format { font: Some(Font::MONOSPACE), color: None },
                        );
                    }
                    for (n, line) in lines.iter().enumerate() {
                        if n > 0 {
                            self.push("\n", Format::default());
                        }
                        self.spans(line, true);
                    }
                }
                Item::List { start, bullets } => {
                    for (n, bullet) in bullets.iter().enumerate() {
                        if n > 0 {
                            self.push("\n", Format::default());
                        }
                        let (items, prefix) = match bullet {
                            markdown::Bullet::Point { items } => (
                                items,
                                start.map_or_else(
                                    || "• ".to_owned(),
                                    |s| format!("{}. ", s + n as u64),
                                ),
                            ),
                            markdown::Bullet::Task { items, done } => (
                                items,
                                if *done { "[x] " } else { "[ ] " }.to_owned(),
                            ),
                        };
                        self.push(&prefix, Format::default());
                        if !self.blocks(items) {
                            return false;
                        }
                    }
                }
                Item::Quote(items) => {
                    if !self.blocks(items) {
                        return false;
                    }
                }
                Item::Rule => {}
                Item::Table { .. } => return false,
            }
        }
        true
    }
}

pub(super) struct Highlights {
    lines: Lines,
    index: usize,
}

impl Highlighter for Highlights {
    type Settings = Lines;
    type Highlight = Format<Font>;
    type Iterator<'a> = std::iter::Cloned<std::slice::Iter<'a, Run>>;

    fn new(lines: &Lines) -> Self {
        Self { lines: lines.clone(), index: 0 }
    }
    fn update(&mut self, lines: &Lines) {
        *self = Self::new(lines);
    }
    fn current_line(&self) -> usize {
        self.index
    }
    fn change_line(&mut self, line: usize) {
        self.index = line;
    }
    fn highlight_line(&mut self, _: &str) -> Self::Iterator<'_> {
        let runs = self.lines.get(self.index);
        self.index += 1;
        runs.map_or(&[][..], Vec::as_slice).iter().cloned()
    }
}

pub(super) fn format(run: &Format<Font>, theme: &Theme) -> Format<Font> {
    let mut result = *run;
    result.color = run.color.map(|color| {
        if color == Theme::Dark.palette().primary {
            super::overlay::accent(theme)
        } else if !theme.extended_palette().is_dark {
            // Markdown's code highlighter emits a dark-theme palette.
            iced::Color::from_rgb(
                color.r * 0.56,
                color.g * 0.56,
                color.b * 0.56,
            )
        } else {
            color
        }
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_local_file_coordinates() {
        #[cfg(windows)]
        let (uri, path) =
            ("file:///C:/Go/src/a%20b.go", PathBuf::from(r"C:\Go\src\a b.go"));
        #[cfg(not(windows))]
        let (uri, path) = (
            "file:///usr/local/go/src/a%20b.go",
            PathBuf::from("/usr/local/go/src/a b.go"),
        );
        for (fragment, line, col) in [
            ("", 0, 0),
            ("#54,6", 53, 5),
            ("#L42", 41, 0),
            ("#L42C8-L44C9", 41, 7),
        ] {
            assert_eq!(
                Target::parse(&format!("{uri}{fragment}")),
                Some(Target::File(path.clone(), line, col))
            );
        }
        for fragment in ["#0,1", "#1,0", "#bad"] {
            assert_eq!(Target::parse(&format!("{uri}{fragment}")), None);
        }
    }

    #[test]
    fn hover_prose_urls_keep_punctuation_and_code_outside_links() {
        let source = r"See https\://blog.golang.org/pipelines, (http://example.org/a?q=1#part). `https://code.example`";
        let hover =
            Hover::new(&markdown::parse(source).collect::<Vec<_>>(), source);
        assert_eq!(hover.links.len(), 2);
        for (link, url) in hover.links.iter().zip([
            "https://blog.golang.org/pipelines",
            "http://example.org/a?q=1#part",
        ]) {
            assert_eq!(&hover.plain[link.columns.clone()], url);
            assert_eq!(link.target, Target::Web(url.into()));
        }
    }

    #[test]
    fn hover_link_ranges_use_display_bytes_and_exclude_remote_files() {
        let source = "查看 [`Go` docs](https://pkg.go.dev/context#Context.Done) [local](file://remote/tmp/a) [run](command:run) <http://example.org>";
        let hover =
            Hover::new(&markdown::parse(source).collect::<Vec<_>>(), source);
        assert_eq!(hover.links.len(), 2);
        assert_eq!(&hover.plain[hover.links[0].columns.clone()], "Go docs");
        assert_eq!(
            hover.links[1].target,
            Target::Web("http://example.org/".into())
        );
    }
}
