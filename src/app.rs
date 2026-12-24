use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEvent, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal;
use ratatui::DefaultTerminal;
use ratatui::layout::Rect;

use serde_json::{Value, json};

use crate::control::ControlServer;
use crate::document::{Document, LinkTarget, PageLink, PdfRect};
use crate::kitty::{
    KittyPageCrop, KittyTransport, LayeredRendererState, RendererState, wrap_command_for_transport,
};
use crate::marks::{MarkStore, NamedMark, default_marks_path};
use crate::pdf::{PdfBackend, PdfSession};
use crate::platform::{kitty_transport, likely_supports_kitty_graphics};
use crate::reference::DocumentRef;
use crate::render::{
    CellPixels, DestinationIndicator, DocumentLayout, DocumentLayoutPage, FollowTag, FrameOffsets,
    PageBitmapKey, PageOverlayFrame, PageRenderPlan, ViewportOffset, ViewportPixels,
    build_document_layout, build_page_render_plan, build_visible_page_plans, cell_pixels_known,
    compose_page_overlay_frame_with_indicator, compose_visible_page_frame,
    compose_visible_page_frame_with_offsets_and_indicator, current_page_for_scroll,
    follow_tag_badge_size, viewport_pixels,
};
use crate::search::{DocumentIndex, SearchMatch};
use crate::ui::{render, viewport_area};

const VIEWPORT_PAN_STEP_PX: u32 = 120;
const DEFAULT_VIEWPORT_AREA: Rect = Rect::new(0, 0, 100, 20);
const DEFAULT_CELL: CellPixels = CellPixels {
    width: 8,
    height: 20,
};
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(200);
const CONTROL_POLL_INTERVAL: Duration = Duration::from_millis(50);
const CONTROL_SCHEMA: &str = "termpdf.control.v1";
const EXTERNAL_ANCHOR_FRACTION: f32 = 0.40;
const EXTERNAL_DEAD_ZONE_FRACTION: f32 = 0.06;
const EXTERNAL_FEEDBACK_DURATION: Duration = Duration::from_secs(1);
const EXTERNAL_FEEDBACK_MAX_MS: u64 = 10_000;
const EXTERNAL_INDICATOR_DEFAULT_PX: u32 = 44;
const EXTERNAL_INDICATOR_DEFAULT_OPACITY: f32 = 0.45;
const EXTERNAL_SNAP_RADIUS_PX: f32 = 24.0;
const EXTERNAL_INDICATOR_MIN_PX: u32 = 8;
const EXTERNAL_INDICATOR_MAX_PX: u32 = 64;
const MOUSE_SCROLL_ROWS: u32 = 3;
const MOUSE_SCROLL_COLUMNS: u32 = 6;
const MOUSE_ZOOM_STEP_PERCENT: i16 = 10;
const COALESCED_ZOOM_LIMIT_PERCENT: i16 = 50;
const JUMP_HISTORY_LIMIT: usize = 100;

type ImageRenderKey = (u64, Rect, (u16, u16, u16, u16), Option<usize>);
type CropData = (
    PageBitmapKey,
    Arc<[u8]>,
    u32,
    u32,
    u32,
    u32,
    u16,
    u16,
    u16,
    u16,
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    pub watch_mode: bool,
    pub kitty_override: Option<bool>,
    pub kitty_probe: Option<bool>,
    pub control_socket: Option<PathBuf>,
}

impl RunOptions {
    pub const fn new(watch_mode: bool) -> Self {
        Self {
            watch_mode,
            kitty_override: None,
            kitty_probe: None,
            control_socket: None,
        }
    }

    pub fn with_control_socket(mut self, control_socket: Option<PathBuf>) -> Self {
        self.control_socket = control_socket;
        self
    }

    pub const fn with_kitty_override(mut self, kitty_override: Option<bool>) -> Self {
        self.kitty_override = kitty_override;
        self
    }

    pub const fn with_kitty_probe(mut self, kitty_probe: Option<bool>) -> Self {
        self.kitty_probe = kitty_probe;
        self
    }
}

impl ClipboardBackend {
    fn memory() -> (Self, ClipboardCapture) {
        let capture = ClipboardCapture {
            text: Rc::new(RefCell::new(None)),
            image: Rc::new(RefCell::new(None)),
        };
        (Self::Memory(capture.clone()), capture)
    }

    fn copy(&self, text: &str) -> io::Result<()> {
        match self {
            Self::System => copy_to_system_clipboard(text),
            Self::Memory(capture) => {
                *capture.text.borrow_mut() = Some(text.to_string());
                Ok(())
            }
        }
    }

    fn copy_image(&self, png: &[u8]) -> io::Result<()> {
        match self {
            Self::System => copy_image_to_system_clipboard(png),
            Self::Memory(capture) => {
                *capture.image.borrow_mut() = Some(png.to_vec());
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug)]
struct FileWatchState {
    path: PathBuf,
    last_identity: Option<FileMetadataIdentity>,
    last_sha256: String,
    last_hash_check: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileMetadataIdentity {
    modified: SystemTime,
    size: u64,
}

struct ReloadedDocument {
    document: Document,
    source_sha256: String,
}

struct InputProtocolGuard {
    keyboard_enhancement: bool,
}

impl Drop for InputProtocolGuard {
    fn drop(&mut self) {
        if self.keyboard_enhancement {
            let _ = execute!(
                io::stdout(),
                PopKeyboardEnhancementFlags,
                DisableMouseCapture
            );
        } else {
            let _ = execute!(io::stdout(), DisableMouseCapture);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Command,
    Outline,
    Search,
    Follow,
    SetMark,
    JumpMark,
    Visual,
    VisualLine,
    VisualBlock,
    Presentation,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Command => "command",
            Self::Outline => "outline",
            Self::Search => "search",
            Self::Follow => "follow",
            Self::SetMark => "set-mark",
            Self::JumpMark => "jump-mark",
            Self::Visual => "visual",
            Self::VisualLine => "visual-line",
            Self::VisualBlock => "visual-block",
            Self::Presentation => "presentation",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextCursor {
    pub page: usize,
    pub line: usize,
    pub glyph: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextSelectionRange {
    pub page: usize,
    pub line: usize,
    pub start_glyph: usize,
    pub end_glyph: usize,
}

#[derive(Clone, Debug)]
pub struct ClipboardCapture {
    text: Rc<RefCell<Option<String>>>,
    image: Rc<RefCell<Option<Vec<u8>>>>,
}

impl ClipboardCapture {
    pub fn text(&self) -> Option<String> {
        self.text.borrow().clone()
    }

    pub fn image(&self) -> Option<Vec<u8>> {
        self.image.borrow().clone()
    }
}

#[derive(Clone, Debug)]
enum ClipboardBackend {
    System,
    Memory(ClipboardCapture),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewMark {
    viewport_offset: ViewportOffset,
    zoom_percent: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PagePoint {
    pub page_index: usize,
    pub x: f32,
    pub y: f32,
    pub page_width: f32,
    pub page_height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IndicatorSize {
    Fixed(u32),
    Adaptive { scale: f64, min: u32, max: u32 },
}

impl IndicatorSize {
    fn resolve(self, cell_height: Option<u32>) -> u32 {
        match self {
            Self::Fixed(px) => px.clamp(EXTERNAL_INDICATOR_MIN_PX, EXTERNAL_INDICATOR_MAX_PX),
            Self::Adaptive { scale, min, max } => {
                let diameter = cell_height
                    .filter(|height| *height > 0)
                    .map(|height| (scale * f64::from(height)).round())
                    .unwrap_or(f64::from(EXTERNAL_INDICATOR_DEFAULT_PX));
                diameter.max(f64::from(min)).min(f64::from(max)) as u32
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisualFeedbackOptions {
    pub feedback: Duration,
    pub indicator_px: Option<IndicatorSize>,
    pub indicator_opacity: f32,
    pub indicator_color: Option<[u8; 3]>,
}

impl Default for VisualFeedbackOptions {
    fn default() -> Self {
        Self {
            feedback: EXTERNAL_FEEDBACK_DURATION,
            indicator_px: None,
            indicator_opacity: EXTERNAL_INDICATOR_DEFAULT_OPACITY,
            indicator_color: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavigationOptions {
    pub anchor: f32,
    pub dead_zone: f32,
    pub visual: VisualFeedbackOptions,
    pub snap: bool,
}

impl Default for NavigationOptions {
    fn default() -> Self {
        Self {
            anchor: EXTERNAL_ANCHOR_FRACTION,
            dead_zone: EXTERNAL_DEAD_ZONE_FRACTION,
            visual: VisualFeedbackOptions::default(),
            snap: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavigationResult {
    pub page_index: usize,
    pub x: f32,
    pub y: f32,
    pub text_cursor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HighlightResult {
    pub page_index: usize,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationError {
    InvalidPage,
    Unavailable(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct ExternalIndicator {
    page_index: usize,
    x: f32,
    y: f32,
    size: IndicatorSize,
    opacity: f32,
    color: [u8; 3],
    until: Instant,
}

impl ExternalIndicator {
    fn render(
        self,
        page_bbox: PdfRect,
        bitmap_width: u32,
        bitmap_height: u32,
        cell_height: Option<u32>,
    ) -> Option<DestinationIndicator> {
        if bitmap_width == 0 || bitmap_height == 0 {
            return None;
        }
        let scale_x = page_bbox.width.max(1.0) / bitmap_width as f32;
        let scale_y = page_bbox.height.max(1.0) / bitmap_height as f32;
        let outer = self.size.resolve(cell_height) as f32;
        Some(DestinationIndicator {
            bounds: PdfRect::new(
                self.x - outer * scale_x / 2.0,
                self.y - outer * scale_y / 2.0,
                outer * scale_x,
                outer * scale_y,
            ),
            opacity: self.opacity.clamp(0.0, 1.0),
            color: self.color,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FollowHint {
    label: String,
    page: usize,
    link_index: usize,
    area: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FollowClusterKey {
    page: usize,
    first_link_index: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NavigationBatch {
    pan_x: i32,
    pan_y: i32,
    zoom: i16,
    zoom_mouse: Option<MouseEvent>,
    presentation_delta: isize,
}

impl NavigationBatch {
    fn add_pan_x(&mut self, delta: i32) {
        self.pan_x = coalesce_axis_i32(self.pan_x, delta);
    }

    fn add_pan_y(&mut self, delta: i32) {
        self.pan_y = coalesce_axis_i32(self.pan_y, delta);
    }

    fn add_zoom(&mut self, delta: i16, mouse: Option<MouseEvent>) {
        self.zoom = coalesce_axis_i16(self.zoom, delta)
            .clamp(-COALESCED_ZOOM_LIMIT_PERCENT, COALESCED_ZOOM_LIMIT_PERCENT);
        self.zoom_mouse = if self.zoom == 0 { None } else { mouse };
    }

    fn add_presentation_delta(&mut self, delta: isize) {
        self.presentation_delta = coalesce_axis_isize(self.presentation_delta, delta);
    }
}

#[derive(Clone, Debug)]
pub struct VisibleFollowHint {
    pub label: String,
    pub area: Rect,
}

#[derive(Clone, Debug)]
struct CachedDocumentLayout {
    doc_generation: u64,
    viewport_height: u32,
    zoom_percent: u16,
    layout: Arc<DocumentLayout>,
}

#[derive(Clone, Debug)]
pub struct App {
    document: Document,
    source_sha256: String,
    pending_external_click: Option<PagePoint>,
    pending_external_cursor: Option<PagePoint>,
    external_indicator: Option<ExternalIndicator>,
    doc_generation: u64,
    layout_cache: RefCell<Option<CachedDocumentLayout>>,
    index: DocumentIndex,
    pdf_path: Option<PathBuf>,
    zoom_percent: u16,
    viewport_offset: ViewportOffset,
    viewport: Option<ViewportPixels>,
    dark_mode: bool,
    command_input: String,
    search_input: String,
    matches: Vec<SearchMatch>,
    active_match: Option<usize>,
    highlight_search: bool,
    mode: Mode,
    status: String,
    kitty_supported: bool,
    render_nonce: u64,
    should_quit: bool,
    count_buffer: String,
    pending_g: bool,
    follow_input: String,
    follow_hints: Vec<FollowHint>,
    follow_cluster_rotations: HashMap<FollowClusterKey, usize>,
    marks: HashMap<char, ViewMark>,
    named_marks: BTreeMap<String, NamedMark>,
    mark_store: Option<MarkStore>,
    marks_path: Option<PathBuf>,
    marks_document_key: Option<String>,
    marks_dirty: bool,
    jump_back: Vec<NamedMark>,
    jump_forward: Vec<NamedMark>,
    presentation_page: Option<usize>,
    outline_cursor: usize,
    text_cursor: Option<TextCursor>,
    visual_anchor: Option<TextCursor>,
    focused_ref: Option<DocumentRef>,
    focused_image: Option<(usize, usize)>,
    pending_image_copy: Option<(usize, usize)>,
    clipboard: ClipboardBackend,
}

pub fn run(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    backend: &PdfBackend,
    session: &mut PdfSession,
    options: RunOptions,
) -> io::Result<()> {
    let mut renderer_state = RendererState::default();
    let mut layered_renderer = LayeredRendererState::default();
    let mut needs_tui_redraw = true;
    let mut outline_open_prev = false;
    let mut cached_window: Option<terminal::WindowSize> = None;
    let mut last_image_key: Option<ImageRenderKey> = None;
    let mut invalidate_kitty_images = false;
    let mut reload_kitty_images = false;
    let allow_kitty_crop =
        std::env::var_os("TERMPDF_KITTY_CROP").as_deref() != Some(OsStr::new("0"));
    let mut watch_state = if options.watch_mode {
        Some(FileWatchState::from_session(session))
    } else {
        None
    };
    let mut control = match options.control_socket.as_deref() {
        Some(path) => Some(ControlServer::bind(path)?),
        None => None,
    };
    let transport = kitty_transport();

    execute!(io::stdout(), EnableMouseCapture)?;
    let mut input_protocol = InputProtocolGuard {
        keyboard_enhancement: false,
    };
    let keyboard_enhancement = terminal::supports_keyboard_enhancement().unwrap_or(false);
    if keyboard_enhancement {
        execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        input_protocol.keyboard_enhancement = true;
    }

    app.kitty_supported = options
        .kitty_override
        .or(options.kitty_probe)
        .unwrap_or_else(likely_supports_kitty_graphics);
    app.status = app.default_status();

    let run_result = (|| -> io::Result<()> {
        while !app.should_quit {
            if needs_tui_redraw {
                let completed = terminal.draw(|frame| render(frame, app))?;

                let overlay_area = viewport_area(completed.area, app.mode() == Mode::Presentation);
                if control.is_some() && !app.kitty_supported() {
                    let window = match cached_window.as_ref() {
                        Some(window) => clone_window_size(window),
                        None => {
                            let window = terminal::window_size()?;
                            cached_window = Some(clone_window_size(&window));
                            window
                        }
                    };
                    app.update_viewport(viewport_pixels(overlay_area, window));
                }
                if app.kitty_supported() {
                    let outline_open = app.outline_visible();
                    let window = match cached_window.as_ref() {
                        Some(window) => clone_window_size(window),
                        None => {
                            let window = terminal::window_size()?;
                            cached_window = Some(clone_window_size(&window));
                            window
                        }
                    };
                    let use_crop_layer = allow_kitty_crop && cell_pixels_known(&window);

                    if invalidate_kitty_images {
                        // Zellij drops Kitty image data when a pane or the outer
                        // terminal is resized. Invalidate both renderers once so
                        // the next frame re-uploads visible pages instead of
                        // reusing image IDs the terminal no longer knows.
                        let stdout = io::stdout();
                        let mut writer = BufWriter::new(stdout.lock());
                        for command in renderer_state.clear_commands() {
                            let command = wrap_command_for_transport(&command, transport);
                            writer.write_all(command.as_bytes())?;
                        }
                        layered_renderer.clear_all(transport, &mut writer)?;
                        writer.flush()?;
                        last_image_key = None;
                        invalidate_kitty_images = false;
                    }
                    if reload_kitty_images {
                        // A document reload keeps the old terminal images visible
                        // until the next frame transmits and places the new page
                        // images. Retire the old image IDs at the end of that frame.
                        layered_renderer.invalidate_document();
                        last_image_key = None;
                        reload_kitty_images = false;
                    }

                    if outline_open && !outline_open_prev {
                        let stdout = io::stdout();
                        let mut writer = BufWriter::new(stdout.lock());
                        if use_crop_layer {
                            layered_renderer.hide_placements(transport, &mut writer)?;
                        }
                        for command in renderer_state.clear_commands() {
                            let command = wrap_command_for_transport(&command, transport);
                            writer.write_all(command.as_bytes())?;
                        }
                        writer.flush()?;
                    }
                    if !outline_open {
                        let window_key = (window.width, window.height, window.columns, window.rows);
                        let image_key = (
                            app.render_nonce,
                            overlay_area,
                            window_key,
                            app.presentation_page,
                        );
                        if outline_open_prev || last_image_key != Some(image_key) {
                            maybe_render_page_images(
                                app,
                                session,
                                overlay_area,
                                clone_window_size(&window),
                                use_crop_layer,
                                &mut renderer_state,
                                &mut layered_renderer,
                                transport,
                            )?;
                            last_image_key = Some(image_key);
                            if app.presentation_page.is_none() && !event::poll(Duration::ZERO)? {
                                prewarm_adjacent_page(app, session, overlay_area, window);
                            }
                        }
                    }
                    outline_open_prev = outline_open;
                }

                needs_tui_redraw = false;
            }

            if let Some(watch_state) = watch_state.as_mut()
                && let Some(reloaded) = maybe_reload_document(backend, session, watch_state)?
            {
                app.replace_document_preserving_view_position_with_source_sha256(
                    reloaded.document,
                    Some(reloaded.source_sha256),
                );
                if let Some(control) = control.as_mut() {
                    control.send(&json!({
                        "event": "reload",
                        "schema": CONTROL_SCHEMA,
                        "generation": app.source_sha256(),
                        "page_count": app.document().page_count(),
                    }));
                }
                reload_kitty_images = true;
                needs_tui_redraw = true;
                continue;
            }

            if let Some(control_server) = control.as_mut() {
                let commands = control_server.poll()?;
                let mut control_redraw = false;
                for command in commands {
                    if !control_server.is_connected() {
                        break;
                    }
                    control_redraw |= handle_control_command(app, control_server, &command);
                }
                if control_redraw {
                    needs_tui_redraw = true;
                    continue;
                }
            }

            if app.clear_expired_external_indicator() {
                needs_tui_redraw = true;
            }

            let poll_interval = if control.is_some() {
                CONTROL_POLL_INTERVAL
            } else {
                WATCH_POLL_INTERVAL
            };
            let ready = if control.is_some() || options.watch_mode {
                event::poll(poll_interval)?
            } else {
                true
            };
            if ready {
                let first = event::read()?;
                let batch = read_event_batch(first)?;
                let (saw_meaningful, saw_resize) = inspect_event_batch(&batch);
                if saw_resize {
                    cached_window = None;
                    invalidate_kitty_images = true;
                }
                app.handle_events(batch);
                if let Some(click) = app.take_external_click()
                    && let Some(control) = control.as_mut()
                {
                    control.send(&json!({
                        "event": "click",
                        "schema": CONTROL_SCHEMA,
                        "generation": app.source_sha256(),
                        "page_index": click.page_index,
                        "x": click.x,
                        "y": click.y,
                        "page_width": click.page_width,
                        "page_height": click.page_height,
                    }));
                }
                if let Some(cursor) = app.take_external_cursor()
                    && let Some(control) = control.as_mut()
                {
                    control.send(&json!({
                        "event": "cursor",
                        "schema": CONTROL_SCHEMA,
                        "generation": app.source_sha256(),
                        "page_index": cursor.page_index,
                        "x": cursor.x,
                        "y": cursor.y,
                        "page_width": cursor.page_width,
                        "page_height": cursor.page_height,
                    }));
                }
                let copied = fulfill_pending_image_copy(app, session);
                if saw_meaningful || saw_resize || copied {
                    needs_tui_redraw = true;
                }
            }
        }
        Ok(())
    })();

    let cleanup_result = (|| -> io::Result<()> {
        if app.kitty_supported() {
            let stdout = io::stdout();
            let mut writer = BufWriter::new(stdout.lock());
            layered_renderer.clear_all(transport, &mut writer)?;
            for command in renderer_state.clear_commands() {
                let command = wrap_command_for_transport(&command, transport);
                writer.write_all(command.as_bytes())?;
            }
            writer.flush()?;
        }
        Ok(())
    })();

    match run_result {
        Err(error) => Err(error),
        Ok(()) => cleanup_result,
    }
}

fn inspect_event_batch(events: &[Event]) -> (bool, bool) {
    let mut saw_meaningful = false;
    let mut saw_resize = false;
    for event in events {
        match event {
            Event::Resize(_, _) => {
                saw_resize = true;
                saw_meaningful = true;
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                saw_meaningful = true;
            }
            Event::Mouse(mouse)
                if matches!(
                    mouse.kind,
                    MouseEventKind::Down(MouseButton::Left)
                        | MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollDown
                        | MouseEventKind::ScrollLeft
                        | MouseEventKind::ScrollRight
                ) =>
            {
                saw_meaningful = true;
            }
            _ => {}
        }
    }
    (saw_meaningful, saw_resize)
}

fn fulfill_pending_image_copy(app: &mut App, session: &PdfSession) -> bool {
    let Some((page, image)) = app.pending_image_copy.take() else {
        return false;
    };

    match session.extract_image_png(page, image) {
        Ok(png) => app.complete_image_copy(&png),
        Err(error) => app.status = format!("image copy failed: {error}"),
    }
    true
}

fn read_event_batch(first: Event) -> io::Result<Vec<Event>> {
    let mut events = vec![first];
    while event::poll(Duration::ZERO)? {
        events.push(event::read()?);
    }
    Ok(events)
}

fn send_state(app: &App, control: &mut ControlServer) {
    let pages = app
        .document()
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            json!({
                "index": index,
                "x": page.bbox.x,
                "y": page.bbox.y,
                "width": page.bbox.width,
                "height": page.bbox.height,
            })
        })
        .collect::<Vec<_>>();
    control.send(&json!({
        "event": "state",
        "schema": CONTROL_SCHEMA,
        "path": app.file_path().map(|path| path.display().to_string()),
        "generation": app.source_sha256(),
        "page_count": app.document().page_count(),
        "pages": pages,
        "current_page": app.cursor_page(),
        "visible_page": app.visible_page(),
        "zoom": app.zoom_percent(),
        "viewport": {
            "area": {
                "x": app.viewport().area.x,
                "y": app.viewport().area.y,
                "width": app.viewport().area.width,
                "height": app.viewport().area.height,
            },
            "cell": {
                "width": app.viewport().cell.width,
                "height": app.viewport().cell.height,
                "known": app.viewport().cell_pixels_known,
            },
            "x": app.viewport_offset.x,
            "y": app.viewport_offset.y,
            "width": app.viewport().width,
            "height": app.viewport().height,
        },
    }));
}

fn control_error(control: &mut ControlServer, message: impl Into<String>) {
    control.send(&json!({
        "event": "error",
        "schema": CONTROL_SCHEMA,
        "message": message.into(),
    }));
}

fn handle_control_command(app: &mut App, control: &mut ControlServer, command: &Value) -> bool {
    match command.get("command").and_then(Value::as_str) {
        Some("state") => {
            send_state(app, control);
            false
        }
        Some("ping") => {
            control.send(&json!({"event": "pong", "schema": CONTROL_SCHEMA}));
            false
        }
        Some("goto") => {
            let (page_index, x, y) = match parse_command_page_point(command, "goto") {
                Ok(point) => point,
                Err(message) => {
                    control_error(control, message);
                    return false;
                }
            };
            let expected = match optional_string(command, "expected_generation") {
                Ok(value) => value,
                Err(message) => {
                    control_error(control, message);
                    return false;
                }
            };
            if let Some(expected) = expected
                && expected != app.source_sha256()
            {
                control.send(&json!({
                    "event": "stale",
                    "schema": CONTROL_SCHEMA,
                    "generation": app.source_sha256(),
                }));
                return false;
            }
            let options = match parse_navigation_options(command) {
                Ok(options) => options,
                Err(message) => {
                    control_error(control, message);
                    return false;
                }
            };

            let result = match app.navigate_to_page_point_with_options(page_index, x, y, options) {
                Ok(result) => result,
                Err(NavigationError::InvalidPage) => {
                    control_error(control, format!("invalid page index: {page_index}"));
                    return false;
                }
                Err(NavigationError::Unavailable(mode)) => {
                    control_error(
                        control,
                        format!("navigation is unavailable while TermPDF is in {mode} mode"),
                    );
                    return false;
                }
            };
            control.send(&json!({
                "event": "goto",
                "schema": CONTROL_SCHEMA,
                "ok": true,
                "generation": app.source_sha256(),
                "page_index": result.page_index,
                "x": result.x,
                "y": result.y,
                "text_cursor": result.text_cursor,
            }));
            true
        }
        Some("highlight") => {
            let (page_index, x, y) = match parse_command_page_point(command, "highlight") {
                Ok(point) => point,
                Err(message) => {
                    control_error(control, message);
                    return false;
                }
            };
            let expected = match optional_string(command, "expected_generation") {
                Ok(value) => value,
                Err(message) => {
                    control_error(control, message);
                    return false;
                }
            };
            if let Some(expected) = expected
                && expected != app.source_sha256()
            {
                control.send(&json!({
                    "event": "stale",
                    "schema": CONTROL_SCHEMA,
                    "generation": app.source_sha256(),
                }));
                return false;
            }
            let options = match parse_visual_options(command) {
                Ok(options) => options,
                Err(message) => {
                    control_error(control, message);
                    return false;
                }
            };

            let result = match app.highlight_page_point_with_options(page_index, x, y, options) {
                Ok(result) => result,
                Err(NavigationError::InvalidPage) => {
                    control_error(control, format!("invalid page index: {page_index}"));
                    return false;
                }
                Err(NavigationError::Unavailable(mode)) => {
                    control_error(
                        control,
                        format!("highlight is unavailable while TermPDF is in {mode} mode"),
                    );
                    return false;
                }
            };
            control.send(&json!({
                "event": "highlight",
                "schema": CONTROL_SCHEMA,
                "ok": true,
                "generation": app.source_sha256(),
                "page_index": result.page_index,
                "x": result.x,
                "y": result.y,
            }));
            true
        }
        Some(other) => {
            control_error(control, format!("unknown command: {other}"));
            false
        }
        None => {
            control_error(control, "missing command");
            false
        }
    }
}

fn parse_command_page_point(command: &Value, name: &str) -> Result<(usize, f32, f32), String> {
    let page_index = command
        .get("page_index")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{name} requires an integer page_index"))?;
    let page_index =
        usize::try_from(page_index).map_err(|_| "page_index is out of range".to_string())?;
    let x = command
        .get("x")
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{name} requires numeric x and y"))?;
    let y = command
        .get("y")
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{name} requires numeric x and y"))?;
    let (x, y) = (x as f32, y as f32);
    if !x.is_finite() || !y.is_finite() {
        return Err(format!("{name} coordinates must be finite"));
    }
    Ok((page_index, x, y))
}

fn optional_string<'a>(command: &'a Value, name: &str) -> Result<Option<&'a str>, String> {
    match command.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(format!("{name} must be a string")),
    }
}

fn parse_navigation_options(command: &Value) -> Result<NavigationOptions, String> {
    let mut options = NavigationOptions {
        visual: parse_visual_options(command)?,
        ..NavigationOptions::default()
    };

    if let Some(value) = command.get("anchor").filter(|value| !value.is_null()) {
        let value = value
            .as_f64()
            .ok_or_else(|| "anchor must be a number".to_string())?;
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err("anchor must be between 0 and 1".to_string());
        }
        options.anchor = value as f32;
    }

    if let Some(value) = command.get("dead_zone").filter(|value| !value.is_null()) {
        let value = value
            .as_f64()
            .ok_or_else(|| "dead_zone must be a number".to_string())?;
        if !value.is_finite() || !(0.0..=0.5).contains(&value) {
            return Err("dead_zone must be between 0 and 0.5".to_string());
        }
        options.dead_zone = value as f32;
    }

    if let Some(value) = command.get("snap").filter(|value| !value.is_null()) {
        options.snap = value
            .as_bool()
            .ok_or_else(|| "snap must be a boolean".to_string())?;
    }

    Ok(options)
}

fn parse_visual_options(command: &Value) -> Result<VisualFeedbackOptions, String> {
    let mut options = VisualFeedbackOptions::default();

    if let Some(value) = command.get("feedback_ms").filter(|value| !value.is_null()) {
        let value = value
            .as_u64()
            .ok_or_else(|| "feedback_ms must be a non-negative integer".to_string())?;
        if value > EXTERNAL_FEEDBACK_MAX_MS {
            return Err(format!(
                "feedback_ms must be at most {EXTERNAL_FEEDBACK_MAX_MS}"
            ));
        }
        options.feedback = Duration::from_millis(value);
    }

    if let Some(value) = command
        .get("indicator_opacity")
        .filter(|value| !value.is_null())
    {
        let value = value
            .as_f64()
            .ok_or_else(|| "indicator_opacity must be a number".to_string())?;
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err("indicator_opacity must be between 0 and 1".to_string());
        }
        options.indicator_opacity = value as f32;
    }

    if let Some(value) = command
        .get("indicator_color")
        .filter(|value| !value.is_null())
    {
        options.indicator_color = Some(parse_indicator_color(value)?);
    }

    if let Some(value) = command.get("indicator_px").filter(|value| !value.is_null()) {
        options.indicator_px = Some(parse_indicator_size(value)?);
    }

    Ok(options)
}

fn parse_indicator_color(value: &Value) -> Result<[u8; 3], String> {
    let text = value
        .as_str()
        .ok_or_else(|| "indicator_color must be a #RRGGBB string".to_string())?;
    let bytes = text.as_bytes();
    if bytes.len() != 7 || bytes[0] != b'#' {
        return Err("indicator_color must be a #RRGGBB string".to_string());
    }
    let mut color = [0u8; 3];
    for (index, channel) in color.iter_mut().enumerate() {
        let start = 1 + index * 2;
        let high = hex_digit(bytes[start])
            .ok_or_else(|| "indicator_color must be a #RRGGBB string".to_string())?;
        let low = hex_digit(bytes[start + 1])
            .ok_or_else(|| "indicator_color must be a #RRGGBB string".to_string())?;
        *channel = (high << 4) | low;
    }
    Ok(color)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_indicator_size(value: &Value) -> Result<IndicatorSize, String> {
    if let Some(value) = value.as_u64() {
        let value = u32::try_from(value).map_err(|_| "indicator_px is out of range".to_string())?;
        return checked_indicator_px(value).map(IndicatorSize::Fixed);
    }
    if !value.is_object() {
        return Err("indicator_px must be an integer or a sizing object".to_string());
    }

    let mut relative_to = None;
    let mut scale = None;
    let mut min = None;
    let mut max = None;
    for (name, value) in value.as_object().expect("checked object") {
        match name.as_str() {
            "relative_to" => {
                relative_to = Some(
                    value
                        .as_str()
                        .ok_or_else(|| "indicator_px.relative_to must be a string".to_string())?,
                );
            }
            "scale" => {
                let value = value
                    .as_f64()
                    .ok_or_else(|| "indicator_px.scale must be a number".to_string())?;
                if !value.is_finite() || value <= 0.0 {
                    return Err("indicator_px.scale must be a finite positive number".to_string());
                }
                scale = Some(value);
            }
            "min" => min = Some(parse_indicator_bound(name, value)?),
            "max" => max = Some(parse_indicator_bound(name, value)?),
            other => {
                return Err(format!("unknown indicator_px sizing field: {other}"));
            }
        }
    }

    if relative_to != Some("cell_height") {
        return Err("indicator_px.relative_to must be \"cell_height\"".to_string());
    }
    let scale = scale.ok_or_else(|| "indicator_px requires scale".to_string())?;
    let min = min.ok_or_else(|| "indicator_px requires min".to_string())?;
    let max = max.ok_or_else(|| "indicator_px requires max".to_string())?;
    if min > max {
        return Err("indicator_px min must not exceed max".to_string());
    }

    Ok(IndicatorSize::Adaptive { scale, min, max })
}

fn parse_indicator_bound(name: &str, value: &Value) -> Result<u32, String> {
    let value = value
        .as_u64()
        .ok_or_else(|| format!("indicator_px.{name} must be an integer"))?;
    let value = u32::try_from(value).map_err(|_| format!("indicator_px.{name} is out of range"))?;
    checked_indicator_px(value)
}

fn checked_indicator_px(value: u32) -> Result<u32, String> {
    if !(EXTERNAL_INDICATOR_MIN_PX..=EXTERNAL_INDICATOR_MAX_PX).contains(&value) {
        return Err(format!(
            "indicator_px must be between {EXTERNAL_INDICATOR_MIN_PX} and {EXTERNAL_INDICATOR_MAX_PX}"
        ));
    }
    Ok(value)
}

fn maybe_reload_document(
    backend: &PdfBackend,
    session: &mut PdfSession,
    watch_state: &mut FileWatchState,
) -> io::Result<Option<ReloadedDocument>> {
    if !watch_state.should_hash()? {
        return Ok(None);
    }

    let Some(before) = file_metadata_identity(&watch_state.path)? else {
        return Ok(None);
    };
    let bytes = match std::fs::read(&watch_state.path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(after) = file_metadata_identity(&watch_state.path)? else {
        return Ok(None);
    };
    if before != after {
        return Ok(None);
    }
    let source_sha256 = crate::pdf::source_sha256_for_bytes(&bytes);
    watch_state.last_hash_check = Instant::now();
    if source_sha256 == watch_state.last_sha256 {
        watch_state.last_identity = Some(after);
        return Ok(None);
    }
    let reloaded = match backend.open_session_from_bytes(&watch_state.path, bytes) {
        Ok(reloaded) => reloaded,
        Err(_) => return Ok(None),
    };
    let document = reloaded.document().clone();
    debug_assert_eq!(reloaded.source_sha256(), source_sha256);
    *session = reloaded;
    watch_state.last_identity = Some(after);
    watch_state.last_sha256.clone_from(&source_sha256);

    Ok(Some(ReloadedDocument {
        document,
        source_sha256,
    }))
}

fn clone_window_size(window: &terminal::WindowSize) -> terminal::WindowSize {
    terminal::WindowSize {
        rows: window.rows,
        columns: window.columns,
        width: window.width,
        height: window.height,
    }
}

#[allow(clippy::too_many_arguments)]
fn maybe_render_page_images(
    app: &mut App,
    session: &mut PdfSession,
    image_area: Rect,
    window: terminal::WindowSize,
    use_crop_layer: bool,
    renderer_state: &mut RendererState,
    layered_renderer: &mut LayeredRendererState,
    transport: KittyTransport,
) -> io::Result<()> {
    let viewport = viewport_pixels(image_area, window);
    app.update_viewport(viewport);

    if use_crop_layer {
        return render_layered_kitty_images(app, session, viewport, layered_renderer, transport);
    }

    let frames = if let Some(page_index) = app.presentation_page {
        build_presentation_frame(app, session, viewport, page_index)?
            .into_iter()
            .collect::<Vec<_>>()
    } else {
        build_document_frames(app, session, viewport)?
    };

    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    for command in renderer_state.prepare_commands(&frames) {
        let command = wrap_command_for_transport(&command, transport);
        writer.write_all(command.as_bytes())?;
    }
    writer.flush()?;
    renderer_state.confirm_commands_written();

    Ok(())
}

fn render_layered_kitty_images(
    app: &App,
    session: &mut PdfSession,
    viewport: ViewportPixels,
    layered_renderer: &mut LayeredRendererState,
    transport: KittyTransport,
) -> io::Result<()> {
    let dark_mode = app.dark_mode();
    let mut crops_data: Vec<CropData> = Vec::new();
    let mut overlays: Vec<PageOverlayFrame> = Vec::new();

    if let Some(page_index) = app.presentation_page {
        let page_bbox = app.document().pages[page_index].bbox;
        if let Some(plan) = build_page_render_plan(
            page_index,
            page_bbox,
            viewport,
            app.zoom_factor(),
            ViewportOffset::default(),
        ) {
            let rgba = session
                .render_page_bitmap(page_index, plan.bitmap_width, plan.bitmap_height, dark_mode)
                .map_err(io::Error::other)?;
            let visible_w = plan
                .crop_width
                .min(plan.bitmap_width.saturating_sub(plan.crop_x));
            let visible_h = plan
                .crop_height
                .min(plan.bitmap_height.saturating_sub(plan.crop_y));
            let frame_w =
                u32::from(plan.placement_columns.max(1)) * u32::from(viewport.cell.width.max(1));
            let frame_h =
                u32::from(plan.placement_rows.max(1)) * u32::from(viewport.cell.height.max(1));
            let off_x_px = frame_w.saturating_sub(visible_w) / 2;
            let off_y_px = frame_h.saturating_sub(visible_h) / 2;
            let cell_w = u32::from(viewport.cell.width.max(1));
            let cell_h = u32::from(viewport.cell.height.max(1));
            let placement_col = plan.placement_col + (off_x_px / cell_w) as u16;
            let placement_row = plan.placement_row + (off_y_px / cell_h) as u16;
            let frame_offset_x = (off_x_px % cell_w) as u16;
            let frame_offset_y = (off_y_px % cell_h) as u16;

            crops_data.push((
                PageBitmapKey {
                    page_index,
                    bitmap_width: plan.bitmap_width,
                    bitmap_height: plan.bitmap_height,
                    dark_mode,
                },
                rgba,
                plan.crop_x,
                plan.crop_y,
                visible_w,
                visible_h,
                placement_col,
                placement_row,
                frame_offset_x,
                frame_offset_y,
            ));

            if let Some(overlay) = build_overlay_for_page(
                app,
                page_index,
                plan.bitmap_width,
                plan.bitmap_height,
                plan.crop_x,
                plan.crop_y,
                visible_w,
                visible_h,
                placement_col,
                placement_row,
                frame_offset_x,
                frame_offset_y,
                page_bbox,
                viewport.cell,
            ) {
                overlays.push(overlay);
            }
        }
    } else {
        let layout = app.document_layout_for(viewport);
        let plans = build_visible_page_plans(&layout, viewport, app.viewport_offset());
        crops_data.reserve(plans.len());

        for plan in plans {
            let page_bbox = app.document().pages[plan.page_index].bbox;
            let rgba = session
                .render_page_bitmap(
                    plan.page_index,
                    plan.bitmap_width,
                    plan.bitmap_height,
                    dark_mode,
                )
                .map_err(io::Error::other)?;
            crops_data.push((
                PageBitmapKey {
                    page_index: plan.page_index,
                    bitmap_width: plan.bitmap_width,
                    bitmap_height: plan.bitmap_height,
                    dark_mode,
                },
                rgba,
                plan.crop_x,
                plan.crop_y,
                plan.crop_width,
                plan.crop_height,
                plan.placement_col,
                plan.placement_row,
                plan.frame_offset_x,
                plan.frame_offset_y,
            ));

            if let Some(overlay) = build_overlay_for_page(
                app,
                plan.page_index,
                plan.bitmap_width,
                plan.bitmap_height,
                plan.crop_x,
                plan.crop_y,
                plan.crop_width,
                plan.crop_height,
                plan.placement_col,
                plan.placement_row,
                plan.frame_offset_x,
                plan.frame_offset_y,
                page_bbox,
                viewport.cell,
            ) {
                overlays.push(overlay);
            }
        }
    }

    let crops = crops_data
        .iter()
        .map(
            |(
                key,
                rgba,
                crop_x,
                crop_y,
                crop_width,
                crop_height,
                placement_col,
                placement_row,
                frame_offset_x,
                frame_offset_y,
            )| KittyPageCrop {
                key: *key,
                rgba,
                crop_x: *crop_x,
                crop_y: *crop_y,
                crop_width: *crop_width,
                crop_height: *crop_height,
                placement_col: *placement_col,
                placement_row: *placement_row,
                frame_offset_x: *frame_offset_x,
                frame_offset_y: *frame_offset_y,
            },
        )
        .collect::<Vec<_>>();

    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    layered_renderer.write_frame(&crops, &overlays, transport, &mut writer)?;
    writer.flush()?;
    layered_renderer.confirm_commands_written();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_overlay_for_page(
    app: &App,
    page_index: usize,
    bitmap_width: u32,
    bitmap_height: u32,
    crop_x: u32,
    crop_y: u32,
    visible_width: u32,
    visible_height: u32,
    placement_col: u16,
    placement_row: u16,
    frame_offset_x: u16,
    frame_offset_y: u16,
    page_bbox: PdfRect,
    cell: CellPixels,
) -> Option<PageOverlayFrame> {
    let passive_highlights = if app.highlight_search() {
        app.match_bounds_for_page(page_index)
    } else {
        Vec::new()
    };
    let active_highlight = if app.highlight_search() {
        app.active_match_bounds_for_page(page_index)
    } else {
        None
    };
    let follow_tags = app.follow_tags_for_page(page_index);
    let selection_highlights = app.selection_bounds_for_page(page_index);
    let cursor_highlight = app.cursor_bounds_for_page(page_index);
    let indicator = app.destination_indicator_for_page(page_index, bitmap_width, bitmap_height);

    if passive_highlights.is_empty()
        && active_highlight.is_none()
        && follow_tags.is_empty()
        && selection_highlights.is_empty()
        && cursor_highlight.is_none()
        && indicator.is_none()
    {
        return None;
    }

    compose_page_overlay_frame_with_indicator(
        page_index,
        bitmap_width,
        bitmap_height,
        crop_x,
        crop_y,
        visible_width,
        visible_height,
        placement_col,
        placement_row,
        frame_offset_x,
        frame_offset_y,
        page_bbox,
        cell,
        &passive_highlights,
        active_highlight,
        &selection_highlights,
        cursor_highlight,
        indicator,
        &follow_tags,
    )
}

fn prewarm_adjacent_page(
    app: &App,
    session: &mut PdfSession,
    image_area: Rect,
    window: terminal::WindowSize,
) {
    let page_count = app.document().page_count();
    if page_count <= 1 {
        return;
    }
    let viewport = viewport_pixels(image_area, window);
    let layout = app.document_layout_for(viewport);
    let current = current_page_for_scroll(&layout, app.viewport_offset().y, viewport.height);
    let dark_mode = app.dark_mode();

    for candidate in [current.checked_add(1), current.checked_sub(1)]
        .into_iter()
        .flatten()
    {
        if candidate >= page_count {
            continue;
        }
        let Some(page_layout) = layout.pages.get(candidate) else {
            continue;
        };
        let key = PageBitmapKey {
            page_index: candidate,
            bitmap_width: page_layout.bitmap_width,
            bitmap_height: page_layout.bitmap_height,
            dark_mode,
        };
        if !session.has_cached_bitmap(key) {
            let _ = session.render_page_bitmap(
                candidate,
                page_layout.bitmap_width,
                page_layout.bitmap_height,
                dark_mode,
            );
            break;
        }
    }
}

fn build_document_frames(
    app: &App,
    session: &mut PdfSession,
    viewport: ViewportPixels,
) -> io::Result<Vec<crate::render::RenderedPage>> {
    let layout = app.document_layout_for(viewport);
    let plans = build_visible_page_plans(&layout, viewport, app.viewport_offset());
    let mut frames = Vec::with_capacity(plans.len());

    for plan in plans {
        let page_bbox = app.document().pages[plan.page_index].bbox;
        let rendered = session
            .render_page(PageRenderPlan {
                page_index: plan.page_index,
                area: plan.area,
                placement_col: plan.placement_col,
                placement_row: plan.placement_row,
                bitmap_width: plan.bitmap_width,
                bitmap_height: plan.bitmap_height,
                crop_x: plan.crop_x,
                crop_y: plan.crop_y,
                crop_width: plan.crop_width,
                crop_height: plan.crop_height,
                placement_columns: plan.placement_columns,
                placement_rows: plan.placement_rows,
            })
            .map_err(io::Error::other)?;

        let passive_highlights = if app.highlight_search() {
            app.match_bounds_for_page(plan.page_index)
        } else {
            Vec::new()
        };
        let active_highlight = if app.highlight_search() {
            app.active_match_bounds_for_page(plan.page_index)
        } else {
            None
        };
        let follow_tags = app.follow_tags_for_page(plan.page_index);
        let selection_highlights = app.selection_bounds_for_page(plan.page_index);
        let cursor_highlight = app.cursor_bounds_for_page(plan.page_index);
        let indicator = app.destination_indicator_for_page(
            plan.page_index,
            plan.bitmap_width,
            plan.bitmap_height,
        );

        frames.push(compose_visible_page_frame_with_offsets_and_indicator(
            rendered,
            page_bbox,
            viewport.cell,
            app.dark_mode(),
            &passive_highlights,
            active_highlight,
            &selection_highlights,
            cursor_highlight,
            indicator,
            &follow_tags,
            Some(FrameOffsets {
                x: u32::from(plan.frame_offset_x),
                y: u32::from(plan.frame_offset_y),
            }),
        ));
    }

    Ok(frames)
}

fn build_presentation_frame(
    app: &App,
    session: &mut PdfSession,
    viewport: ViewportPixels,
    page_index: usize,
) -> io::Result<Option<crate::render::RenderedPage>> {
    let page_bbox = app.document().pages[page_index].bbox;
    let Some(plan) = build_page_render_plan(
        page_index,
        page_bbox,
        viewport,
        app.zoom_factor(),
        ViewportOffset::default(),
    ) else {
        return Ok(None);
    };

    let rendered = session.render_page(plan).map_err(io::Error::other)?;
    let passive_highlights = if app.highlight_search() {
        app.match_bounds_for_page(page_index)
    } else {
        Vec::new()
    };
    let active_highlight = if app.highlight_search() {
        app.active_match_bounds_for_page(page_index)
    } else {
        None
    };
    let follow_tags = app.follow_tags_for_page(page_index);
    let selection_highlights = app.selection_bounds_for_page(page_index);
    let cursor_highlight = app.cursor_bounds_for_page(page_index);

    Ok(Some(compose_visible_page_frame(
        rendered,
        page_bbox,
        viewport.cell,
        app.dark_mode(),
        &passive_highlights,
        active_highlight,
        &selection_highlights,
        cursor_highlight,
        &follow_tags,
    )))
}

impl App {
    pub fn new(document: Document) -> Self {
        Self::with_optional_path(document, None)
    }

    pub fn with_path(document: Document, pdf_path: PathBuf) -> Self {
        Self::with_optional_path(document, Some(pdf_path))
    }

    pub fn with_path_and_source_sha256(
        document: Document,
        pdf_path: PathBuf,
        source_sha256: String,
    ) -> Self {
        Self::with_optional_path_and_marks_path(
            document,
            Some(pdf_path),
            default_marks_path(),
            Some(source_sha256),
        )
    }

    fn with_optional_path(document: Document, pdf_path: Option<PathBuf>) -> Self {
        Self::with_optional_path_and_marks_path(document, pdf_path, default_marks_path(), None)
    }

    fn with_optional_path_and_marks_path(
        document: Document,
        pdf_path: Option<PathBuf>,
        marks_path: Option<PathBuf>,
        source_sha256: Option<String>,
    ) -> Self {
        let generation = source_sha256.clone().unwrap_or_default();
        let index = DocumentIndex::build(&document);
        let (mark_store, named_marks, marks_document_key, mark_store_error) =
            match (pdf_path.as_deref(), marks_path.as_ref()) {
                (Some(pdf_path), Some(marks_path)) => {
                    let store = match source_sha256.as_ref() {
                        Some(source_sha256) => Ok(MarkStore::for_document_with_sha256(
                            pdf_path,
                            marks_path.clone(),
                            source_sha256.clone(),
                        )),
                        None => MarkStore::for_document(pdf_path, marks_path.clone()),
                    };
                    match store {
                        Ok(mut store) => {
                            let document_key = Some(store.document_key().to_string());
                            match store.load() {
                                Ok(marks) => (Some(store), marks, document_key, None),
                                Err(error) => {
                                    (Some(store), BTreeMap::new(), document_key, Some(error))
                                }
                            }
                        }
                        Err(error) => (None, BTreeMap::new(), None, Some(error)),
                    }
                }
                _ => (None, BTreeMap::new(), None, None),
            };
        let mut app = Self {
            document,
            source_sha256: generation,
            pending_external_click: None,
            pending_external_cursor: None,
            external_indicator: None,
            doc_generation: 0,
            layout_cache: RefCell::new(None),
            index,
            pdf_path,
            zoom_percent: 100,
            viewport_offset: ViewportOffset::default(),
            viewport: None,
            dark_mode: false,
            command_input: String::new(),
            search_input: String::new(),
            matches: Vec::new(),
            active_match: None,
            highlight_search: true,
            mode: Mode::Normal,
            status: String::new(),
            kitty_supported: false,
            render_nonce: 0,
            should_quit: false,
            count_buffer: String::new(),
            pending_g: false,
            follow_input: String::new(),
            follow_hints: Vec::new(),
            follow_cluster_rotations: HashMap::new(),
            marks: HashMap::new(),
            named_marks,
            mark_store,
            marks_path,
            marks_document_key,
            marks_dirty: false,
            jump_back: Vec::new(),
            jump_forward: Vec::new(),
            presentation_page: None,
            outline_cursor: 0,
            text_cursor: None,
            visual_anchor: None,
            focused_ref: None,
            focused_image: None,
            pending_image_copy: None,
            clipboard: ClipboardBackend::System,
        };
        app.status = mark_store_error
            .map(|error| format!("marks unavailable: {error}"))
            .unwrap_or_else(|| app.default_status());
        app
    }

    pub fn with_memory_clipboard_for_tests(document: Document) -> (Self, ClipboardCapture) {
        let (clipboard, capture) = ClipboardBackend::memory();
        let mut app = Self::with_optional_path(document, None);
        app.clipboard = clipboard;
        (app, capture)
    }

    pub fn with_path_and_memory_clipboard_for_tests(
        document: Document,
        pdf_path: PathBuf,
        marks_path: PathBuf,
    ) -> (Self, ClipboardCapture) {
        let (clipboard, capture) = ClipboardBackend::memory();
        let mut app = Self::with_optional_path_and_marks_path(
            document,
            Some(pdf_path),
            Some(marks_path),
            None,
        );
        app.clipboard = clipboard;
        (app, capture)
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    pub fn file_path(&self) -> Option<&Path> {
        self.pdf_path.as_deref()
    }

    pub fn replace_document_preserving_view_position(&mut self, document: Document) {
        self.replace_document_preserving_view_position_with_source_sha256(document, None);
    }

    fn replace_document_preserving_view_position_with_source_sha256(
        &mut self,
        document: Document,
        source_sha256: Option<String>,
    ) {
        let new_generation = source_sha256.clone();
        let viewport = self.viewport();
        let old_layout = self.document_layout_for(viewport);
        let old_center_x = self.viewport_offset.x.saturating_add(viewport.width / 2);
        let old_center_y = self.viewport_offset.y.saturating_add(viewport.height / 2);
        let old_page_index = self.cursor_page();
        let anchor = old_layout
            .pages
            .get(old_page_index)
            .copied()
            .map(|page_layout| {
                let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
                (
                    old_page_index,
                    relative_position(old_center_x, page_left, page_layout.bitmap_width),
                    relative_position(old_center_y, page_layout.doc_y, page_layout.bitmap_height),
                )
            });

        self.document = document;
        self.external_indicator = None;
        if let Some(generation) = new_generation {
            self.source_sha256 = generation;
        }
        self.doc_generation = self.doc_generation.wrapping_add(1);
        self.layout_cache.borrow_mut().take();
        self.index = DocumentIndex::build(&self.document);
        let mut document_changed = true;
        let mark_reload_error = if let (Some(pdf_path), Some(marks_path)) =
            (self.pdf_path.as_deref(), self.marks_path.as_ref())
        {
            let reopened = match source_sha256 {
                Some(source_sha256) => Ok(MarkStore::for_document_with_sha256(
                    pdf_path,
                    marks_path.clone(),
                    source_sha256,
                )),
                None => MarkStore::for_document(pdf_path, marks_path.clone()),
            };
            match reopened {
                Ok(mut reopened) => {
                    let same_document =
                        self.marks_document_key.as_deref() == Some(reopened.document_key());
                    document_changed = !same_document;
                    self.marks_document_key = Some(reopened.document_key().to_string());
                    match reopened.load() {
                        Ok(marks) => {
                            if !same_document {
                                self.jump_back.clear();
                                self.jump_forward.clear();
                                self.named_marks = marks;
                                self.marks_dirty = false;
                            } else if !self.marks_dirty {
                                self.named_marks = marks;
                            }
                            if !same_document || !self.marks_dirty {
                                self.mark_store = Some(reopened);
                            }
                            None
                        }
                        Err(error) => {
                            if !same_document {
                                self.mark_store = Some(reopened);
                                self.named_marks.clear();
                                self.marks_dirty = false;
                                self.jump_back.clear();
                                self.jump_forward.clear();
                            }
                            Some(error)
                        }
                    }
                }
                Err(error) => {
                    self.mark_store = None;
                    self.marks_document_key = None;
                    self.named_marks.clear();
                    self.marks_dirty = false;
                    self.jump_back.clear();
                    self.jump_forward.clear();
                    Some(error)
                }
            }
        } else {
            self.named_marks.clear();
            self.marks_document_key = None;
            self.marks_dirty = false;
            self.jump_back.clear();
            self.jump_forward.clear();
            None
        };
        self.focused_ref = None;
        self.focused_image = None;
        self.pending_image_copy = None;
        if document_changed {
            self.marks.clear();
        }
        self.matches = self.index.search(&self.search_input);
        self.active_match = self
            .active_match
            .filter(|index| *index < self.matches.len());
        if self.matches.is_empty() {
            self.active_match = None;
        }

        let new_layout = self.document_layout_for(viewport);
        if let Some((page_index, relative_x, relative_y)) = anchor {
            let target_page = page_index.min(self.document.page_count().saturating_sub(1));
            if let Some(page_layout) = new_layout.pages.get(target_page).copied() {
                let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
                let center_x = page_left
                    .saturating_add((relative_x * page_layout.bitmap_width as f32).round() as u32);
                let center_y = page_layout
                    .doc_y
                    .saturating_add((relative_y * page_layout.bitmap_height as f32).round() as u32);
                self.viewport_offset.x = center_x.saturating_sub(viewport.width / 2);
                self.viewport_offset.y = center_y.saturating_sub(viewport.height / 2);
            }
        }
        self.clamp_viewport_offset_with(&new_layout, viewport);

        if self.mode == Mode::Follow {
            self.follow_input.clear();
            self.follow_hints = self.build_follow_hints();
            self.follow_cluster_rotations.clear();
            if self.follow_hints.is_empty() {
                self.mode = Mode::Normal;
            }
        }

        if let Some(page_index) = self.presentation_page {
            let last_page = self.document.page_count().saturating_sub(1);
            self.presentation_page = Some(page_index.min(last_page));
        }

        if matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            self.mode = Mode::Normal;
            self.visual_anchor = None;
            self.text_cursor = None;
        } else if document_changed {
            self.text_cursor = None;
        } else {
            self.text_cursor = self
                .text_cursor
                .map(|cursor| self.clamp_text_cursor(cursor));
        }

        self.bump_render_nonce();
        self.status = mark_reload_error
            .map(|error| format!("document reloaded; marks unavailable: {error}"))
            .unwrap_or_else(|| self.default_status());
    }

    pub fn cursor_page(&self) -> usize {
        if let Some(page_index) = self.presentation_page {
            return page_index;
        }
        if let Some((page_index, _)) = self.focused_image {
            return page_index;
        }
        if let Some(reference) = self.focused_ref {
            return reference.page_index();
        }
        if let Some(cursor) = self.text_cursor {
            return self.clamp_text_cursor(cursor).page;
        }

        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        current_page_for_scroll(&layout, self.viewport_offset.y, viewport.height)
    }

    pub fn cursor_line(&self) -> usize {
        if self.presentation_page.is_some() {
            return 0;
        }
        if let Some(cursor) = self.text_cursor {
            return self.clamp_text_cursor(cursor).line;
        }

        let page_index = self.cursor_page();
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let Some(page_layout) = layout.pages.get(page_index).copied() else {
            return 0;
        };
        let page = &self.document.pages[page_index];
        if page.lines.is_empty() {
            return 0;
        }

        let viewport_center = self.viewport_offset.y.saturating_add(viewport.height / 2);
        page.lines
            .iter()
            .enumerate()
            .min_by_key(|(_, line)| {
                let line_center = line_center_y_px(line.bbox, page.bbox, page_layout);
                viewport_center.abs_diff(page_layout.doc_y.saturating_add(line_center))
            })
            .map(|(line_index, _)| line_index)
            .unwrap_or(0)
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn kitty_supported(&self) -> bool {
        self.kitty_supported
    }

    pub fn zoom_factor(&self) -> f32 {
        self.zoom_percent as f32 / 100.0
    }

    pub fn zoom_percent(&self) -> u16 {
        self.zoom_percent
    }

    fn source_sha256(&self) -> &str {
        &self.source_sha256
    }

    fn visible_page(&self) -> usize {
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        current_page_for_scroll(&layout, self.viewport_offset.y, viewport.height)
    }

    pub fn take_external_click(&mut self) -> Option<PagePoint> {
        self.pending_external_click.take()
    }

    pub fn take_external_cursor(&mut self) -> Option<PagePoint> {
        self.pending_external_cursor.take()
    }

    pub fn clear_expired_external_indicator(&mut self) -> bool {
        if self
            .external_indicator
            .is_some_and(|indicator| Instant::now() >= indicator.until)
        {
            self.external_indicator = None;
            self.bump_render_nonce();
            return true;
        }
        false
    }

    pub fn external_indicator_bounds(&self) -> Option<(usize, PdfRect)> {
        let indicator = self.external_indicator?;
        if Instant::now() >= indicator.until {
            return None;
        }
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let page_layout = layout.pages.get(indicator.page_index)?;
        let page = self.document.pages.get(indicator.page_index)?;
        let render = indicator.render(
            page.bbox,
            page_layout.bitmap_width,
            page_layout.bitmap_height,
            self.terminal_cell_height(),
        )?;
        Some((indicator.page_index, render.bounds))
    }

    fn terminal_cell_height(&self) -> Option<u32> {
        let viewport = self.viewport();
        viewport
            .cell_pixels_known
            .then_some(u32::from(viewport.cell.height))
            .filter(|height| *height > 0)
    }

    fn destination_indicator_for_page(
        &self,
        page_index: usize,
        bitmap_width: u32,
        bitmap_height: u32,
    ) -> Option<DestinationIndicator> {
        let indicator = self.external_indicator?;
        if indicator.page_index != page_index || Instant::now() >= indicator.until {
            return None;
        }
        let page = self.document.pages.get(page_index)?;
        indicator.render(
            page.bbox,
            bitmap_width,
            bitmap_height,
            self.terminal_cell_height(),
        )
    }

    fn current_cursor_point(&self) -> Option<PagePoint> {
        let reference = self.current_ref();
        let page_index = reference.page_index();
        let page = self.document.pages.get(page_index)?;
        let bbox = match reference {
            DocumentRef::Page { .. } => page
                .lines
                .first()
                .map(|line| line.bbox)
                .unwrap_or(page.bbox),
            DocumentRef::TextLine { line, .. } => page.lines.get(line)?.bbox,
            DocumentRef::Glyph { line, glyph, .. } => page.lines.get(line)?.glyphs.get(glyph)?.bbox,
            DocumentRef::Link { link, .. } => page.links.get(link)?.bbox,
            DocumentRef::Image { image, .. } => page.images.get(image)?.bbox,
        };
        Some(PagePoint {
            page_index,
            x: bbox.x + bbox.width / 2.0,
            y: bbox.y + bbox.height / 2.0,
            page_width: page.bbox.width,
            page_height: page.bbox.height,
        })
    }

    pub fn page_point_at_cell(&self, column: u16, row: u16) -> Option<PagePoint> {
        let viewport = self.viewport();
        let area = viewport.area;
        if column < area.x
            || row < area.y
            || column >= area.x.saturating_add(area.width)
            || row >= area.y.saturating_add(area.height)
        {
            return None;
        }

        let x = u32::from(column - area.x)
            .saturating_mul(u32::from(viewport.cell.width))
            .saturating_add(self.viewport_offset.x);
        let y = u32::from(row - area.y)
            .saturating_mul(u32::from(viewport.cell.height))
            .saturating_add(self.viewport_offset.y);
        let layout = self.document_layout_for(viewport);

        for page_layout in &layout.pages {
            let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
            if x < page_left
                || x >= page_left.saturating_add(page_layout.bitmap_width)
                || y < page_layout.doc_y
                || y >= page_layout.doc_y.saturating_add(page_layout.bitmap_height)
            {
                continue;
            }
            let page = self.document.pages.get(page_layout.page_index)?;
            let relative_x = (x - page_left) as f32 / page_layout.bitmap_width.max(1) as f32;
            let relative_y =
                (y - page_layout.doc_y) as f32 / page_layout.bitmap_height.max(1) as f32;
            return Some(PagePoint {
                page_index: page_layout.page_index,
                x: page.bbox.x + relative_x * page.bbox.width,
                y: page.bbox.y + (1.0 - relative_y) * page.bbox.height,
                page_width: page.bbox.width,
                page_height: page.bbox.height,
            });
        }

        None
    }

    fn set_text_cursor_at_page_point(
        &mut self,
        page_index: usize,
        x: f32,
        y: f32,
        max_distance_px: Option<f32>,
        bitmap_width: u32,
        bitmap_height: u32,
    ) -> Option<PdfRect> {
        self.text_cursor = None;
        self.focused_ref = None;
        self.focused_image = None;
        self.pending_image_copy = None;

        let max_distance_px = max_distance_px?;
        let page = self.document.pages.get(page_index)?;
        let scale_x = page.bbox.width.max(1.0) / bitmap_width.max(1) as f32;
        let scale_y = page.bbox.height.max(1.0) / bitmap_height.max(1) as f32;
        let mut best: Option<(usize, usize, PdfRect, f32)> = None;
        for (line_index, line) in page.lines.iter().enumerate() {
            for (glyph_index, glyph) in line.glyphs.iter().enumerate() {
                let dx = (glyph.bbox.x + glyph.bbox.width / 2.0 - x) / scale_x;
                let dy = (glyph.bbox.y + glyph.bbox.height / 2.0 - y) / scale_y;
                let distance = dx * dx + dy * dy;
                if best.is_none_or(|(_, _, _, best_distance)| distance < best_distance) {
                    best = Some((line_index, glyph_index, glyph.bbox, distance));
                }
            }
        }
        let (line, glyph, bounds, distance) = best?;
        if distance.sqrt() > max_distance_px {
            return None;
        }
        self.text_cursor = Some(TextCursor {
            page: page_index,
            line,
            glyph,
        });
        Some(bounds)
    }

    /// Navigate to a PDF page point (bottom-left origin) without using text refs.
    pub fn navigate_to_page_point(&mut self, page_index: usize, x: f32, y: f32) -> bool {
        self.navigate_to_page_point_with_options(page_index, x, y, NavigationOptions::default())
            .is_ok()
    }

    pub fn navigate_to_page_point_with_options(
        &mut self,
        page_index: usize,
        x: f32,
        y: f32,
        options: NavigationOptions,
    ) -> Result<NavigationResult, NavigationError> {
        if self.mode != Mode::Normal {
            return Err(NavigationError::Unavailable(self.mode.name()));
        }
        let Some(page_bbox) = self.document.pages.get(page_index).map(|page| page.bbox) else {
            return Err(NavigationError::InvalidPage);
        };
        let width = page_bbox.width.max(1.0);
        let height = page_bbox.height.max(1.0);
        let x = x.clamp(page_bbox.x, page_bbox.x + width);
        let y = y.clamp(page_bbox.y, page_bbox.y + height);

        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let Some(page_layout) = layout.pages.get(page_index).copied() else {
            return Err(NavigationError::InvalidPage);
        };

        let old_cursor = self.text_cursor;
        let old_indicator = self.external_indicator.map(|indicator| {
            (
                indicator.page_index,
                indicator.x,
                indicator.y,
                indicator.size,
                indicator.opacity,
                indicator.color,
            )
        });
        let glyph = self.set_text_cursor_at_page_point(
            page_index,
            x,
            y,
            options.snap.then_some(EXTERNAL_SNAP_RADIUS_PX),
            page_layout.bitmap_width,
            page_layout.bitmap_height,
        );
        let (center_x, center_y, text_cursor) = match glyph {
            Some(bounds) => (
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
                true,
            ),
            None => (x, y, false),
        };
        self.set_external_indicator(page_index, center_x, center_y, options.visual);

        let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
        let target_x = page_left.saturating_add(
            (((center_x - page_bbox.x) / width) * page_layout.bitmap_width as f32)
                .round()
                .clamp(0.0, page_layout.bitmap_width as f32) as u32,
        );
        let target_y = page_layout.doc_y.saturating_add(
            (((page_bbox.height - (center_y - page_bbox.y)) / height)
                * page_layout.bitmap_height as f32)
                .round()
                .clamp(0.0, page_layout.bitmap_height as f32) as u32,
        );

        let anchor_fraction = if options.anchor.is_finite() {
            options.anchor.clamp(0.0, 1.0)
        } else {
            EXTERNAL_ANCHOR_FRACTION
        };
        let dead_zone_fraction = if options.dead_zone.is_finite() {
            options.dead_zone.clamp(0.0, 0.5)
        } else {
            EXTERNAL_DEAD_ZONE_FRACTION
        };
        let mut scrolled = false;
        let anchor = self.viewport_offset.y as f32 + viewport.height as f32 * anchor_fraction;
        let dead_zone = viewport.height as f32 * dead_zone_fraction;
        let target_y = target_y as f32;
        let visible_y = target_y >= self.viewport_offset.y as f32
            && target_y < (self.viewport_offset.y + viewport.height) as f32;
        if !visible_y || target_y < anchor - dead_zone || target_y > anchor + dead_zone {
            self.viewport_offset.y =
                (target_y - viewport.height as f32 * anchor_fraction).max(0.0) as u32;
            scrolled = true;
        }
        if target_x < self.viewport_offset.x
            || target_x > self.viewport_offset.x.saturating_add(viewport.width)
        {
            self.viewport_offset.x = target_x.saturating_sub(viewport.width / 2);
            scrolled = true;
        }
        if scrolled {
            self.clamp_viewport_offset_with(&layout, viewport);
        }

        let new_indicator = self.external_indicator.map(|indicator| {
            (
                indicator.page_index,
                indicator.x,
                indicator.y,
                indicator.size,
                indicator.opacity,
                indicator.color,
            )
        });
        if self.text_cursor != old_cursor || scrolled || old_indicator != new_indicator {
            self.bump_render_nonce();
        }
        self.status = self.default_status();
        Ok(NavigationResult {
            page_index,
            x: center_x,
            y: center_y,
            text_cursor,
        })
    }

    fn set_external_indicator(
        &mut self,
        page_index: usize,
        x: f32,
        y: f32,
        visual: VisualFeedbackOptions,
    ) {
        self.external_indicator = if visual.feedback.is_zero() {
            None
        } else {
            Some(ExternalIndicator {
                page_index,
                x,
                y,
                size: visual
                    .indicator_px
                    .unwrap_or(IndicatorSize::Fixed(EXTERNAL_INDICATOR_DEFAULT_PX)),
                opacity: visual.indicator_opacity,
                color: visual
                    .indicator_color
                    .unwrap_or(crate::render::DESTINATION_INDICATOR_RGB),
                until: Instant::now() + visual.feedback,
            })
        };
    }

    /// Show temporary feedback at an exact PDF point without navigating.
    pub fn highlight_page_point_with_options(
        &mut self,
        page_index: usize,
        x: f32,
        y: f32,
        visual: VisualFeedbackOptions,
    ) -> Result<HighlightResult, NavigationError> {
        if self.mode != Mode::Normal {
            return Err(NavigationError::Unavailable(self.mode.name()));
        }
        let Some(page_bbox) = self.document.pages.get(page_index).map(|page| page.bbox) else {
            return Err(NavigationError::InvalidPage);
        };
        let x = x.clamp(page_bbox.x, page_bbox.x + page_bbox.width.max(1.0));
        let y = y.clamp(page_bbox.y, page_bbox.y + page_bbox.height.max(1.0));

        let old_indicator = self.external_indicator.map(|indicator| {
            (
                indicator.page_index,
                indicator.x,
                indicator.y,
                indicator.size,
                indicator.opacity,
                indicator.color,
            )
        });
        self.set_external_indicator(page_index, x, y, visual);
        let new_indicator = self.external_indicator.map(|indicator| {
            (
                indicator.page_index,
                indicator.x,
                indicator.y,
                indicator.size,
                indicator.opacity,
                indicator.color,
            )
        });
        if old_indicator != new_indicator {
            self.bump_render_nonce();
        }
        Ok(HighlightResult { page_index, x, y })
    }

    pub fn dark_mode(&self) -> bool {
        self.dark_mode
    }

    pub fn text_cursor(&self) -> TextCursor {
        self.current_text_cursor()
    }

    pub fn selection_ranges(&self) -> Vec<TextSelectionRange> {
        self.visual_selection_ranges()
    }

    pub fn selected_text(&self) -> Option<String> {
        self.visual_selected_text()
    }

    pub fn focused_image(&self) -> Option<(usize, usize)> {
        self.focused_image
    }

    pub fn pending_image_copy(&self) -> Option<(usize, usize)> {
        self.pending_image_copy
    }

    pub fn complete_image_copy(&mut self, png: &[u8]) {
        self.pending_image_copy = None;
        self.status = match self.clipboard.copy_image(png) {
            Ok(()) => format!("copied image ({} bytes)", png.len()),
            Err(error) => format!("image copy failed: {error}"),
        };
    }

    pub fn viewport_offset(&self) -> ViewportOffset {
        self.viewport_offset
    }

    pub fn active_search_match(&self) -> Option<&SearchMatch> {
        self.active_match.and_then(|index| self.matches.get(index))
    }

    pub fn highlight_search(&self) -> bool {
        self.highlight_search
    }

    pub fn active_match_bounds(&self) -> Option<PdfRect> {
        self.active_match_bounds_for_page(self.cursor_page())
    }

    pub fn active_match_bounds_for_page(&self, page: usize) -> Option<PdfRect> {
        self.active_search_match()
            .filter(|matched| matched.page == page)
            .and_then(|matched| self.index.selection_bounds_for_match(matched))
    }

    pub fn current_page_match_bounds(&self) -> Vec<PdfRect> {
        self.match_bounds_for_page(self.cursor_page())
    }

    pub fn match_bounds_for_page(&self, page: usize) -> Vec<PdfRect> {
        let start = self.matches.partition_point(|matched| matched.page < page);
        let end = start + self.matches[start..].partition_point(|matched| matched.page == page);
        self.index
            .selection_bounds_for_page_matches(&self.matches[start..end], page)
    }

    pub fn selection_bounds_for_page(&self, page: usize) -> Vec<PdfRect> {
        self.selection_ranges()
            .into_iter()
            .filter(|range| range.page == page)
            .filter_map(|range| self.selection_range_bounds(range))
            .collect()
    }

    pub fn cursor_bounds_for_page(&self, page: usize) -> Option<PdfRect> {
        if matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            return None;
        }

        if let Some(reference) = self.focused_ref {
            if reference.page_index() != page {
                return None;
            }
            return match reference {
                DocumentRef::Page { .. } => None,
                DocumentRef::TextLine { line, .. } => self.document.pages[page]
                    .lines
                    .get(line)
                    .map(|line| line.bbox),
                DocumentRef::Glyph { line, glyph, .. } => self.document.pages[page]
                    .lines
                    .get(line)
                    .and_then(|line| line.glyphs.get(glyph))
                    .map(|glyph| glyph.bbox),
                DocumentRef::Link { link, .. } => {
                    self.link_for_ref(page, link).map(|(_, link)| link.bbox)
                }
                DocumentRef::Image { image, .. } => self.document.pages[page]
                    .images
                    .get(image)
                    .map(|image| image.bbox),
            };
        }

        if self.mode == Mode::Normal
            && let Some((image_page, image_index)) = self.focused_image
        {
            if image_page != page {
                return None;
            }
            return self
                .document
                .pages
                .get(page)
                .and_then(|page| page.images.get(image_index))
                .map(|image| image.bbox);
        }

        let cursor = self.current_text_cursor();
        if cursor.page != page {
            return None;
        }

        self.document
            .pages
            .get(cursor.page)
            .and_then(|page| page.lines.get(cursor.line))
            .and_then(|line| line.glyphs.get(cursor.glyph).or_else(|| line.glyphs.last()))
            .map(|glyph| glyph.bbox)
    }

    pub fn visible_follow_hints(&self) -> Vec<VisibleFollowHint> {
        self.rotated_visible_follow_hints_global()
            .into_iter()
            .map(|hint| VisibleFollowHint {
                label: hint.label.clone(),
                area: hint.area,
            })
            .collect()
    }

    pub fn follow_tags_for_page(&self, page_index: usize) -> Vec<FollowTag> {
        if self.mode != Mode::Follow {
            return Vec::new();
        }

        self.rotated_visible_follow_hints_for_page(page_index)
            .into_iter()
            .filter_map(|hint| {
                self.document.pages[page_index]
                    .links
                    .get(hint.link_index)
                    .map(|link| FollowTag {
                        bounds: link.bbox,
                        label: hint.label.clone(),
                    })
            })
            .collect()
    }

    fn rotated_visible_follow_hints_global(&self) -> Vec<&FollowHint> {
        let matching = self
            .follow_hints
            .iter()
            .filter(|hint| hint.label.starts_with(&self.follow_input))
            .collect::<Vec<_>>();

        rotated_follow_hints_by_clusters(&matching, &self.follow_cluster_rotations)
    }

    fn rotated_visible_follow_hints_for_page(&self, page_index: usize) -> Vec<&FollowHint> {
        let matching = self
            .follow_hints
            .iter()
            .filter(|hint| hint.page == page_index && hint.label.starts_with(&self.follow_input))
            .collect::<Vec<_>>();

        rotated_follow_hints_by_clusters(&matching, &self.follow_cluster_rotations)
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }

        match self.mode {
            Mode::Normal => self.handle_normal_mode(key),
            Mode::Command => self.handle_command_mode(key),
            Mode::Outline => self.handle_outline_mode(key),
            Mode::Search => self.handle_search_mode(key),
            Mode::Follow => self.handle_follow_mode(key),
            Mode::SetMark => self.handle_mark_mode(key, true),
            Mode::JumpMark => self.handle_mark_mode(key, false),
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => self.handle_visual_mode(key),
            Mode::Presentation => self.handle_presentation_mode(key),
        }
    }

    pub fn handle_events<I>(&mut self, events: I)
    where
        I: IntoIterator<Item = Event>,
    {
        let mut batch = NavigationBatch::default();

        for event in events {
            match event {
                Event::Key(key) => {
                    if !self.try_accumulate_key_navigation(key, &mut batch) {
                        self.apply_navigation_batch(batch);
                        batch = NavigationBatch::default();
                        self.handle_key(key);
                    }
                }
                Event::Mouse(mouse) => {
                    if !self.try_accumulate_mouse_navigation(mouse, &mut batch) {
                        self.apply_navigation_batch(batch);
                        batch = NavigationBatch::default();
                        self.handle_mouse(mouse);
                    }
                }
                _ => {}
            }
        }

        self.apply_navigation_batch(batch);
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        match self.mode {
            Mode::Normal => self.handle_normal_mouse(mouse),
            Mode::Presentation => self.handle_presentation_mouse(mouse),
            _ => {}
        }
    }

    fn try_accumulate_key_navigation(
        &mut self,
        key: KeyEvent,
        batch: &mut NavigationBatch,
    ) -> bool {
        if key.kind != KeyEventKind::Press {
            return true;
        }

        match self.mode {
            Mode::Normal if self.pending_g || !self.count_buffer.is_empty() => false,
            Mode::Normal => match key.code {
                KeyCode::Char('J') => {
                    batch.add_pan_y(VIEWPORT_PAN_STEP_PX as i32);
                    true
                }
                KeyCode::Char('K') => {
                    batch.add_pan_y(-(VIEWPORT_PAN_STEP_PX as i32));
                    true
                }
                KeyCode::Char('H') => {
                    batch.add_pan_x(-(VIEWPORT_PAN_STEP_PX as i32));
                    true
                }
                KeyCode::Char('L') => {
                    batch.add_pan_x(VIEWPORT_PAN_STEP_PX as i32);
                    true
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    batch.add_pan_y(self.viewport().height.min(i32::MAX as u32) as i32 / 2);
                    true
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    batch.add_pan_y(-(self.viewport().height.min(i32::MAX as u32) as i32 / 2));
                    true
                }
                KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    batch.add_pan_y(self.viewport().height.min(i32::MAX as u32) as i32);
                    true
                }
                KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    batch.add_pan_y(-(self.viewport().height.min(i32::MAX as u32) as i32));
                    true
                }
                KeyCode::Char('+') | KeyCode::Char('=') => {
                    batch.add_zoom(25, None);
                    true
                }
                KeyCode::Char('-') | KeyCode::Char('_') => {
                    batch.add_zoom(-25, None);
                    true
                }
                _ => false,
            },
            Mode::Presentation => match key.code {
                KeyCode::Right
                | KeyCode::Down
                | KeyCode::PageDown
                | KeyCode::Enter
                | KeyCode::Char(' ')
                | KeyCode::Char('l')
                | KeyCode::Char('j') => {
                    batch.add_presentation_delta(1);
                    true
                }
                KeyCode::Left
                | KeyCode::Up
                | KeyCode::PageUp
                | KeyCode::Backspace
                | KeyCode::Char('h')
                | KeyCode::Char('k') => {
                    batch.add_presentation_delta(-1);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn try_accumulate_mouse_navigation(
        &mut self,
        mouse: MouseEvent,
        batch: &mut NavigationBatch,
    ) -> bool {
        match self.mode {
            Mode::Normal => match mouse.kind {
                MouseEventKind::ScrollUp if mouse.modifiers.contains(KeyModifiers::CONTROL) => {
                    batch.add_zoom(MOUSE_ZOOM_STEP_PERCENT, Some(mouse));
                    true
                }
                MouseEventKind::ScrollDown if mouse.modifiers.contains(KeyModifiers::CONTROL) => {
                    batch.add_zoom(-MOUSE_ZOOM_STEP_PERCENT, Some(mouse));
                    true
                }
                MouseEventKind::ScrollUp if mouse.modifiers.contains(KeyModifiers::SHIFT) => {
                    batch.add_pan_x(-(self.mouse_horizontal_scroll_step() as i32));
                    true
                }
                MouseEventKind::ScrollDown if mouse.modifiers.contains(KeyModifiers::SHIFT) => {
                    batch.add_pan_x(self.mouse_horizontal_scroll_step() as i32);
                    true
                }
                MouseEventKind::ScrollUp => {
                    batch.add_pan_y(-(self.mouse_vertical_scroll_step() as i32));
                    true
                }
                MouseEventKind::ScrollDown => {
                    batch.add_pan_y(self.mouse_vertical_scroll_step() as i32);
                    true
                }
                MouseEventKind::ScrollLeft => {
                    batch.add_pan_x(-(self.mouse_horizontal_scroll_step() as i32));
                    true
                }
                MouseEventKind::ScrollRight => {
                    batch.add_pan_x(self.mouse_horizontal_scroll_step() as i32);
                    true
                }
                _ => false,
            },
            Mode::Presentation => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollRight => {
                    batch.add_presentation_delta(1);
                    true
                }
                MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft => {
                    batch.add_presentation_delta(-1);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn apply_navigation_batch(&mut self, batch: NavigationBatch) {
        if batch.pan_x != 0 {
            self.pan_horizontal(batch.pan_x);
        }
        if batch.pan_y != 0 {
            self.pan_vertical(batch.pan_y);
        }
        if batch.zoom != 0 {
            if let Some(mouse) = batch.zoom_mouse {
                self.adjust_zoom_at_mouse(mouse, batch.zoom);
            } else {
                self.adjust_zoom(batch.zoom);
            }
        }
        if batch.presentation_delta != 0 {
            self.advance_presentation(batch.presentation_delta);
        }
    }

    fn handle_normal_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.pending_external_click = self.page_point_at_cell(mouse.column, mouse.row);
            }
            MouseEventKind::ScrollUp if mouse.modifiers.contains(KeyModifiers::CONTROL) => {
                self.adjust_zoom_at_mouse(mouse, MOUSE_ZOOM_STEP_PERCENT)
            }
            MouseEventKind::ScrollDown if mouse.modifiers.contains(KeyModifiers::CONTROL) => {
                self.adjust_zoom_at_mouse(mouse, -MOUSE_ZOOM_STEP_PERCENT)
            }
            MouseEventKind::ScrollUp if mouse.modifiers.contains(KeyModifiers::SHIFT) => {
                self.pan_horizontal(-(self.mouse_horizontal_scroll_step() as i32))
            }
            MouseEventKind::ScrollDown if mouse.modifiers.contains(KeyModifiers::SHIFT) => {
                self.pan_horizontal(self.mouse_horizontal_scroll_step() as i32)
            }
            MouseEventKind::ScrollUp => {
                self.pan_vertical(-(self.mouse_vertical_scroll_step() as i32))
            }
            MouseEventKind::ScrollDown => {
                self.pan_vertical(self.mouse_vertical_scroll_step() as i32)
            }
            MouseEventKind::ScrollLeft => {
                self.pan_horizontal(-(self.mouse_horizontal_scroll_step() as i32))
            }
            MouseEventKind::ScrollRight => {
                self.pan_horizontal(self.mouse_horizontal_scroll_step() as i32)
            }
            _ => {}
        }
    }

    fn handle_presentation_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollRight => self.advance_presentation(1),
            MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft => self.advance_presentation(-1),
            _ => {}
        }
    }

    fn handle_normal_mode(&mut self, key: KeyEvent) {
        if self.pending_g && key.code != KeyCode::Char('g') {
            self.pending_g = false;
        }

        if self.handle_count_prefix(key) {
            return;
        }

        match key.code {
            KeyCode::Char('s') => {
                self.pending_external_cursor = self.current_cursor_point();
            }
            KeyCode::Esc if self.focused_image.is_some() => self.clear_image_focus(),
            KeyCode::Esc => self.clear_search_highlight_and_reset(),
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char(':') => {
                self.count_buffer.clear();
                self.pending_g = false;
                self.mode = Mode::Command;
                self.command_input.clear();
                self.status = ":".to_string();
            }
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.count_buffer.clear();
                self.jump_history_back()
            }
            KeyCode::Char('i') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.count_buffer.clear();
                self.jump_history_forward()
            }
            KeyCode::Char('i') if key.modifiers.contains(KeyModifiers::ALT) => {
                self.count_buffer.clear();
                self.jump_history_forward()
            }
            KeyCode::Tab => self.cycle_image_focus(1),
            KeyCode::BackTab => self.cycle_image_focus(-1),
            KeyCode::Char('y') if self.focused_image.is_some() => self.request_image_copy(),
            KeyCode::Char('j') | KeyCode::Down => self.move_text_cursor_vertical_by_count(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_text_cursor_vertical_by_count(-1),
            KeyCode::Char('h') | KeyCode::Left => self.move_text_cursor_horizontal_by_count(-1),
            KeyCode::Char('l') | KeyCode::Right => self.move_text_cursor_horizontal_by_count(1),
            KeyCode::Char('J') => self.pan_vertical_by_count(1),
            KeyCode::Char('K') => self.pan_vertical_by_count(-1),
            KeyCode::Char('H') => self.pan_horizontal_by_count(-1),
            KeyCode::Char('L') => self.pan_horizontal_by_count(1),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.pan_by_viewport_fraction(1, 2)
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.pan_by_viewport_fraction(-1, 2)
            }
            KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.pan_by_viewport_fraction(1, 1)
            }
            KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.pan_by_viewport_fraction(-1, 1)
            }
            KeyCode::Char('w') => self.move_text_cursor_word_forward_by_count(),
            KeyCode::Char('b') => self.move_text_cursor_word_backward_by_count(),
            KeyCode::Char('$') => self.move_text_cursor_to_line_end(),
            KeyCode::Char('^') => self.move_text_cursor_to_first_non_whitespace(),
            KeyCode::Char('g') => self.handle_gg(),
            KeyCode::Char('G') => self.move_to_last_page(),
            KeyCode::Char('i') => self.toggle_dark_mode(),
            KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_zoom(25),
            KeyCode::Char('-') | KeyCode::Char('_') => self.adjust_zoom(-25),
            KeyCode::Char('0') => self.reset_zoom(),
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
                self.search_input.clear();
                self.status = "/".to_string();
            }
            KeyCode::Char('n') => self.advance_match(true),
            KeyCode::Char('N') => self.advance_match(false),
            KeyCode::Char('f') | KeyCode::Char('F') => self.enter_follow_mode(),
            KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.enter_visual_mode(Mode::VisualBlock)
            }
            KeyCode::Char('v') => self.enter_visual_mode(Mode::Visual),
            KeyCode::Char('V') => self.enter_visual_mode(Mode::VisualLine),
            KeyCode::Char('m') => {
                self.mode = Mode::SetMark;
                self.status = "mark: ".to_string();
            }
            KeyCode::Char('`') => {
                self.mode = Mode::JumpMark;
                self.status = "jump mark: ".to_string();
            }
            KeyCode::Char('t') => self.toggle_outline(),
            KeyCode::F(5) => self.enter_presentation_mode(),
            _ => {
                self.count_buffer.clear();
                self.status = self.default_status();
            }
        }
    }

    fn handle_command_mode(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.command_input.clear();
                self.count_buffer.clear();
                self.pending_g = false;
                self.status = self.default_status();
            }
            KeyCode::Enter => self.submit_command(),
            KeyCode::Backspace => {
                self.command_input.pop();
                self.status = format!(":{}", self.command_input);
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !key.modifiers.intersects(
                        KeyModifiers::CONTROL
                            | KeyModifiers::ALT
                            | KeyModifiers::SUPER
                            | KeyModifiers::HYPER
                            | KeyModifiers::META,
                    ) =>
            {
                self.command_input.push(ch);
                self.status = format!(":{}", self.command_input);
            }
            _ => {}
        }
    }

    fn submit_command(&mut self) {
        let input = self.command_input.trim().to_string();
        self.command_input.clear();
        self.count_buffer.clear();
        self.pending_g = false;
        self.mode = Mode::Normal;
        let (command, argument) = input
            .split_once(char::is_whitespace)
            .map(|(command, argument)| (command, argument.trim()))
            .unwrap_or((input.as_str(), ""));

        match command {
            "goto" => self.command_goto(argument),
            "ref" if argument.is_empty() => {
                self.status = format!("current ref: {}", self.current_ref())
            }
            "ref" => self.command_goto(argument),
            "copy-ref" if argument.is_empty() => self.copy_current_ref(),
            "copy-ref" => self.status = "usage: :copy-ref".to_string(),
            "mark" => self.set_named_mark(argument),
            "jump" => self.jump_to_named_mark(argument),
            "marks" if argument.is_empty() => self.list_named_marks(),
            "marks" => self.status = "usage: :marks".to_string(),
            "delmark" => self.delete_named_mark(argument),
            "" => self.status = self.default_status(),
            _ => self.status = format!("unknown command: {command}"),
        }
    }

    fn command_goto(&mut self, input: &str) {
        if input.is_empty() {
            self.status = "usage: :goto <ref>".to_string();
            return;
        }
        match input.parse::<DocumentRef>() {
            Ok(reference) => match self.navigate_to_ref(reference, true) {
                Ok(()) => self.status = format!("jumped to {reference}"),
                Err(error) => self.status = error,
            },
            Err(error) => self.status = error.to_string(),
        }
    }

    fn copy_current_ref(&mut self) {
        let reference = self.current_ref().to_string();
        self.status = match self.clipboard.copy(&reference) {
            Ok(()) => format!("copied ref {reference}"),
            Err(error) => format!("copy ref failed: {error}"),
        };
    }

    fn set_named_mark(&mut self, name: &str) {
        if let Err(error) = validate_mark_name(name) {
            self.status = error;
            return;
        }
        let mark = self.current_navigation_mark();
        self.named_marks.insert(name.to_string(), mark);
        self.marks_dirty = true;
        if self.pdf_path.is_none() || self.marks_path.is_none() {
            self.status = format!("mark '{name}' set for this session");
            return;
        }
        self.status = match self.persist_named_marks() {
            Ok(()) => {
                self.marks_dirty = false;
                format!("mark '{name}' set at {}", self.current_ref())
            }
            Err(error) => format!("mark '{name}' set for this session; save failed: {error}"),
        };
    }

    fn jump_to_named_mark(&mut self, name: &str) {
        if let Err(error) = validate_mark_name(name) {
            self.status = error;
            return;
        }
        let Some(mark) = self.named_marks.get(name).cloned() else {
            self.status = format!("mark '{name}' not set");
            return;
        };
        self.jump_to_navigation_mark(&mark, true);
        self.status = format!("jumped to mark '{name}'");
    }

    fn list_named_marks(&mut self) {
        if self.named_marks.is_empty() {
            self.status = "no named marks".to_string();
            return;
        }
        self.status = format!(
            "marks: {}",
            self.named_marks
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    fn delete_named_mark(&mut self, name: &str) {
        if let Err(error) = validate_mark_name(name) {
            self.status = error;
            return;
        }
        if self.named_marks.remove(name).is_none() {
            self.status = format!("mark '{name}' not set");
            return;
        }
        self.marks_dirty = true;
        if self.pdf_path.is_none() || self.marks_path.is_none() {
            self.status = format!("mark '{name}' deleted for this session");
            return;
        }
        self.status = match self.persist_named_marks() {
            Ok(()) => {
                self.marks_dirty = false;
                format!("mark '{name}' deleted")
            }
            Err(error) => format!("mark '{name}' deleted for this session; save failed: {error}"),
        };
    }

    fn persist_named_marks(&mut self) -> io::Result<()> {
        if self.mark_store.is_none()
            && let (Some(pdf_path), Some(marks_path)) =
                (self.pdf_path.as_deref(), self.marks_path.as_ref())
        {
            let (store, _) = MarkStore::open(pdf_path, marks_path.clone())?;
            self.marks_document_key = Some(store.document_key().to_string());
            self.mark_store = Some(store);
        }
        let Some(store) = &mut self.mark_store else {
            return Ok(());
        };
        self.named_marks = store.save(&self.named_marks)?;
        Ok(())
    }

    fn current_ref(&self) -> DocumentRef {
        if let Some(reference) = self.focused_ref {
            return reference;
        }
        if let Some((page, image)) = self.focused_image {
            return DocumentRef::Image { page, image };
        }

        let cursor = self.current_text_cursor();
        if self
            .document
            .pages
            .get(cursor.page)
            .is_none_or(|page| page.lines.is_empty())
        {
            return DocumentRef::Page { page: cursor.page };
        }
        if self.line_glyph_count(cursor.page, cursor.line) == 0 {
            DocumentRef::TextLine {
                page: cursor.page,
                line: cursor.line,
            }
        } else {
            DocumentRef::Glyph {
                page: cursor.page,
                line: cursor.line,
                glyph: cursor.glyph,
            }
        }
    }

    fn navigate_to_ref(
        &mut self,
        reference: DocumentRef,
        record_history: bool,
    ) -> Result<(), String> {
        let page_index = reference.page_index();
        let Some(page) = self.document.pages.get(page_index) else {
            return Err(format!("ref {reference} points outside this document"));
        };

        match reference {
            DocumentRef::Page { .. } => {}
            DocumentRef::TextLine { line, .. } => {
                if line >= page.lines.len() {
                    return Err(format!("ref {reference} points to a missing text line"));
                }
            }
            DocumentRef::Glyph { line, glyph, .. } => {
                if line >= page.lines.len() {
                    return Err(format!("ref {reference} points to a missing text line"));
                }
                if glyph >= page.lines[line].glyphs.len() {
                    return Err(format!("ref {reference} points to a missing glyph"));
                }
            }
            DocumentRef::Link { link, .. } => {
                if self.link_for_ref(page_index, link).is_none() {
                    return Err(format!("ref {reference} points to a missing link"));
                }
            }
            DocumentRef::Image { image, .. } => {
                if image >= page.images.len() {
                    return Err(format!("ref {reference} points to a missing image"));
                }
            }
        }

        let jump_origin = record_history.then(|| self.current_navigation_mark());
        let target_zoom = self.zoom_percent;
        self.presentation_page = None;
        self.focused_ref = Some(reference);
        self.focused_image = None;
        self.pending_image_copy = None;

        match reference {
            DocumentRef::Page { page } => {
                self.move_to(page, 0);
                self.focused_ref = Some(reference);
            }
            DocumentRef::TextLine { page, line } => {
                let cursor = self.clamp_text_cursor(TextCursor {
                    page,
                    line,
                    glyph: 0,
                });
                self.text_cursor = Some(cursor);
                self.focus_text_cursor(cursor);
                self.focused_ref = Some(reference);
            }
            DocumentRef::Glyph { page, line, glyph } => {
                let cursor = TextCursor { page, line, glyph };
                self.text_cursor = Some(cursor);
                self.focus_text_cursor(cursor);
                self.focused_ref = Some(reference);
            }
            DocumentRef::Link { page, link } => {
                let bbox = self
                    .link_for_ref(page, link)
                    .map(|(_, link)| link.bbox)
                    .expect("link ref was validated");
                self.text_cursor = None;
                self.focus_bbox(page, bbox);
                self.focused_ref = Some(reference);
            }
            DocumentRef::Image { page, image } => {
                self.text_cursor = None;
                self.focused_image = Some((page, image));
                self.focus_bbox(page, self.document.pages[page].images[image].bbox);
                self.focused_ref = Some(reference);
            }
        }
        self.zoom_percent = target_zoom;
        self.bump_render_nonce();
        if let Some(origin) = jump_origin {
            self.record_completed_jump(origin);
        }
        Ok(())
    }

    fn link_for_ref(&self, page: usize, link: usize) -> Option<(usize, &PageLink)> {
        self.document
            .pages
            .get(page)?
            .links_in_reading_order()
            .into_iter()
            .nth(link)
    }

    fn current_navigation_mark(&self) -> NamedMark {
        let page_index = self
            .current_ref()
            .page_index()
            .min(self.document.page_count().saturating_sub(1));
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let (relative_x, relative_y) = layout
            .pages
            .get(page_index)
            .map(|page_layout| {
                let center_x = self.viewport_offset.x.saturating_add(viewport.width / 2);
                let center_y = self.viewport_offset.y.saturating_add(viewport.height / 2);
                let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
                (
                    relative_position(center_x, page_left, page_layout.bitmap_width)
                        .clamp(0.0, 1.0),
                    relative_position(center_y, page_layout.doc_y, page_layout.bitmap_height)
                        .clamp(0.0, 1.0),
                )
            })
            .unwrap_or((0.5, 0.5));

        NamedMark {
            ref_id: self.current_ref().to_string(),
            page_index,
            relative_x,
            relative_y,
            zoom_percent: self.zoom_percent,
        }
    }

    fn jump_to_navigation_mark(&mut self, mark: &NamedMark, record_history: bool) {
        let jump_origin = record_history.then(|| self.current_navigation_mark());
        self.zoom_percent = mark.zoom_percent.clamp(25, 400);
        let resolved_ref = mark
            .ref_id
            .parse::<DocumentRef>()
            .ok()
            .filter(|reference| self.navigate_to_ref(*reference, false).is_ok());
        if resolved_ref.is_none() {
            self.presentation_page = None;
            self.focused_ref = None;
            self.focused_image = None;
            self.pending_image_copy = None;
            self.text_cursor = None;
        }

        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let page_index = mark
            .page_index
            .min(self.document.page_count().saturating_sub(1));
        if let Some(page_layout) = layout.pages.get(page_index) {
            let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
            let center_x = page_left.saturating_add(
                (mark.relative_x.clamp(0.0, 1.0) * page_layout.bitmap_width as f32).round() as u32,
            );
            let center_y = page_layout.doc_y.saturating_add(
                (mark.relative_y.clamp(0.0, 1.0) * page_layout.bitmap_height as f32).round() as u32,
            );
            self.viewport_offset.x = center_x.saturating_sub(viewport.width / 2);
            self.viewport_offset.y = center_y.saturating_sub(viewport.height / 2);
        }
        self.clamp_viewport_offset_with(&layout, viewport);
        self.bump_render_nonce();
        if let Some(origin) = jump_origin {
            self.record_completed_jump(origin);
        }
    }

    fn record_completed_jump(&mut self, origin: NamedMark) {
        if origin == self.current_navigation_mark() {
            return;
        }
        push_jump_history(&mut self.jump_back, origin);
        self.jump_forward.clear();
    }

    fn jump_history_back(&mut self) {
        let current = self.current_navigation_mark();
        let Some(target) = pop_distinct_jump(&mut self.jump_back, &current) else {
            self.status = "jump history is empty".to_string();
            return;
        };
        push_jump_history(&mut self.jump_forward, current);
        self.jump_to_navigation_mark(&target, false);
        self.status = format!("jumped back to {}", target.ref_id);
    }

    fn jump_history_forward(&mut self) {
        let current = self.current_navigation_mark();
        let Some(target) = pop_distinct_jump(&mut self.jump_forward, &current) else {
            self.status = "forward jump history is empty".to_string();
            return;
        };
        push_jump_history(&mut self.jump_back, current);
        self.jump_to_navigation_mark(&target, false);
        self.status = format!("jumped forward to {}", target.ref_id);
    }

    fn handle_search_mode(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                if self.highlight_search {
                    self.highlight_search = false;
                    self.bump_render_nonce();
                }
                self.status = self.default_status();
            }
            KeyCode::Enter => self.submit_search(),
            KeyCode::Backspace => {
                self.search_input.pop();
                self.status = format!("/{}", self.search_input);
            }
            KeyCode::Char(ch) => {
                self.search_input.push(ch);
                self.status = format!("/{}", self.search_input);
            }
            _ => {}
        }
    }

    pub fn outline_visible(&self) -> bool {
        self.mode == Mode::Outline
    }

    pub fn outline_cursor(&self) -> usize {
        self.outline_cursor
    }

    pub fn outline_entry_count(&self) -> usize {
        self.document.flattened_outline().len()
    }

    fn toggle_outline(&mut self) {
        if self.mode == Mode::Outline {
            self.close_outline();
        } else {
            self.mode = Mode::Outline;
            self.clamp_outline_cursor();
            self.status = self.default_status();
        }
    }

    fn close_outline(&mut self) {
        self.mode = Mode::Normal;
        self.status = self.default_status();
    }

    fn clamp_outline_cursor(&mut self) {
        let last = self.document.flattened_outline().len().saturating_sub(1);
        self.outline_cursor = self.outline_cursor.min(last);
    }

    fn handle_outline_mode(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('t') | KeyCode::Char('q') => self.close_outline(),
            KeyCode::Char('j') | KeyCode::Down => self.move_outline_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_outline_cursor(-1),
            KeyCode::Char('g') | KeyCode::Home => self.move_outline_cursor_to(0),
            KeyCode::Char('G') | KeyCode::End => {
                self.move_outline_cursor_to(self.outline_entry_count().saturating_sub(1))
            }
            KeyCode::Enter => self.jump_to_outline_entry(),
            _ => {}
        }
    }

    fn move_outline_cursor(&mut self, delta: isize) {
        let next = isize::try_from(self.outline_cursor)
            .unwrap_or(isize::MAX)
            .saturating_add(delta);
        self.move_outline_cursor_to(next.max(0) as usize);
    }

    fn move_outline_cursor_to(&mut self, index: usize) {
        let last = self.document.flattened_outline().len().saturating_sub(1);
        self.outline_cursor = index.min(last);
        self.status = self.default_status();
    }

    fn jump_to_outline_entry(&mut self) {
        let entries = self.document.flattened_outline();
        let Some(entry) = entries.get(self.outline_cursor) else {
            self.status = "no outline entries".to_string();
            return;
        };
        let Some(page) = entry.page else {
            self.status = "outline entry has no page destination".to_string();
            return;
        };

        self.focused_image = None;
        self.move_to(page, 0);
        self.mode = Mode::Normal;
        self.status = format!("outline: jumped to {}", entry.title);
    }

    fn handle_follow_mode(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.follow_input.clear();
                self.follow_hints.clear();
                self.follow_cluster_rotations.clear();
                self.bump_render_nonce();
                self.status = self.default_status();
            }
            KeyCode::Char(' ') => {
                self.rotate_follow_hints();
                self.status = self.follow_status();
            }
            KeyCode::Backspace => {
                self.follow_input.pop();
                self.bump_render_nonce();
                self.status = self.follow_status();
            }
            KeyCode::Char(ch) if ch.is_ascii_alphanumeric() => {
                self.follow_input.push(ch.to_ascii_lowercase());
                self.bump_render_nonce();
                self.status = self.follow_status();
                self.maybe_activate_follow_hint();
            }
            _ => {}
        }
    }

    fn enter_visual_mode(&mut self, mode: Mode) {
        self.focused_image = None;
        let cursor = self.current_text_cursor();
        self.focused_ref = None;
        self.pending_image_copy = None;
        self.mode = mode;
        self.text_cursor = Some(cursor);
        self.visual_anchor = Some(cursor);
        self.pending_g = false;
        self.count_buffer.clear();
        self.bump_render_nonce();
        self.status = self.visual_status();
    }

    fn handle_visual_mode(&mut self, key: KeyEvent) {
        if self.handle_count_prefix(key) {
            return;
        }

        match key.code {
            KeyCode::Esc => self.exit_visual_mode(self.default_status()),
            KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.mode == Mode::VisualBlock {
                    self.exit_visual_mode(self.default_status());
                } else {
                    self.mode = Mode::VisualBlock;
                    self.status = self.visual_status();
                    self.bump_render_nonce();
                }
            }
            KeyCode::Char('v') => {
                if self.mode == Mode::Visual {
                    self.exit_visual_mode(self.default_status());
                } else {
                    self.mode = Mode::Visual;
                    self.status = self.visual_status();
                    self.bump_render_nonce();
                }
            }
            KeyCode::Char('V') => {
                if self.mode == Mode::VisualLine {
                    self.exit_visual_mode(self.default_status());
                } else {
                    self.mode = Mode::VisualLine;
                    self.status = self.visual_status();
                    self.bump_render_nonce();
                }
            }
            KeyCode::Char('y') => self.yank_visual_selection(),
            KeyCode::Char('h') | KeyCode::Left => self.move_text_cursor_horizontal_by_count(-1),
            KeyCode::Char('l') | KeyCode::Right => self.move_text_cursor_horizontal_by_count(1),
            KeyCode::Char('j') | KeyCode::Down => self.move_text_cursor_vertical_by_count(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_text_cursor_vertical_by_count(-1),
            KeyCode::Char('w') => self.move_text_cursor_word_forward_by_count(),
            KeyCode::Char('b') => self.move_text_cursor_word_backward_by_count(),
            KeyCode::Char('$') => self.move_text_cursor_to_line_end(),
            KeyCode::Char('^') => self.move_text_cursor_to_first_non_whitespace(),
            _ => {}
        }
    }

    fn exit_visual_mode(&mut self, status: String) {
        let cursor = self
            .text_cursor
            .map(|cursor| self.clamp_text_cursor(cursor));
        self.mode = Mode::Normal;
        self.visual_anchor = None;
        self.text_cursor = cursor;
        self.pending_g = false;
        self.count_buffer.clear();
        self.bump_render_nonce();
        self.status = status;
    }

    fn yank_visual_selection(&mut self) {
        let Some(text) = self.visual_selected_text() else {
            self.exit_visual_mode("nothing selected".to_string());
            return;
        };
        let char_count = text.chars().count();
        match self.clipboard.copy(&text) {
            Ok(()) => self.exit_visual_mode(format!("copied {char_count} chars")),
            Err(error) => self.exit_visual_mode(format!("copy failed: {error}")),
        }
    }

    fn move_text_cursor_horizontal(&mut self, delta: isize) {
        let mut cursor = self.current_text_cursor();
        let glyph_count = self.line_glyph_count(cursor.page, cursor.line);
        if glyph_count == 0 {
            cursor.glyph = 0;
        } else if delta < 0 {
            cursor.glyph = cursor.glyph.saturating_sub(delta.unsigned_abs());
        } else {
            cursor.glyph = cursor
                .glyph
                .saturating_add(delta as usize)
                .min(glyph_count - 1);
        }
        self.set_text_cursor(cursor);
    }

    fn move_text_cursor_horizontal_by_count(&mut self, direction: isize) {
        let count = self.take_count_or_one() as isize;
        self.move_text_cursor_horizontal(direction.saturating_mul(count));
    }

    fn move_text_cursor_vertical(&mut self, delta: isize) {
        let mut cursor = self.current_text_cursor();
        let steps = delta.unsigned_abs();
        for _ in 0..steps {
            cursor = if delta >= 0 {
                self.next_line_cursor(cursor)
            } else {
                self.previous_line_cursor(cursor)
            };
        }
        self.set_text_cursor(cursor);
    }

    fn move_text_cursor_vertical_by_count(&mut self, direction: isize) {
        let count = self.take_count_or_one() as isize;
        self.move_text_cursor_vertical(direction.saturating_mul(count));
    }

    fn move_text_cursor_word_forward_by_count(&mut self) {
        let count = self.take_count_or_one();
        let mut cursor = self.current_text_cursor();
        for _ in 0..count {
            cursor = self.next_word_start_cursor(cursor);
        }
        self.set_text_cursor(cursor);
    }

    fn move_text_cursor_word_backward_by_count(&mut self) {
        let count = self.take_count_or_one();
        let mut cursor = self.current_text_cursor();
        for _ in 0..count {
            cursor = self.previous_word_start_cursor(cursor);
        }
        self.set_text_cursor(cursor);
    }

    fn move_text_cursor_to_line_end(&mut self) {
        self.count_buffer.clear();
        let mut cursor = self.current_text_cursor();
        cursor.glyph = self
            .line_glyph_count(cursor.page, cursor.line)
            .saturating_sub(1);
        self.set_text_cursor(cursor);
    }

    fn move_text_cursor_to_first_non_whitespace(&mut self) {
        self.count_buffer.clear();
        let mut cursor = self.current_text_cursor();
        cursor.glyph = self.first_non_whitespace_glyph(cursor.page, cursor.line);
        self.set_text_cursor(cursor);
    }

    fn set_text_cursor(&mut self, cursor: TextCursor) {
        let cursor = self.clamp_text_cursor(cursor);
        self.focused_ref = None;
        self.focused_image = None;
        self.pending_image_copy = None;
        self.text_cursor = Some(cursor);
        self.focus_text_cursor(cursor);
        self.status = if matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            self.visual_status()
        } else {
            self.default_status()
        };
    }

    fn current_text_cursor(&self) -> TextCursor {
        if matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            return self
                .clamp_text_cursor(self.text_cursor.unwrap_or_else(|| self.cursor_at_view()));
        }

        self.clamp_text_cursor(self.text_cursor.unwrap_or_else(|| self.cursor_at_view()))
    }

    fn cursor_at_view(&self) -> TextCursor {
        let page = self.cursor_page();
        let line = self.cursor_line();
        let glyph = self.glyph_at_view_center(page, line);
        self.clamp_text_cursor(TextCursor { page, line, glyph })
    }

    fn glyph_at_view_center(&self, page: usize, line: usize) -> usize {
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let Some(page_layout) = layout.pages.get(page).copied() else {
            return 0;
        };
        let Some(page_ref) = self.document.pages.get(page) else {
            return 0;
        };
        let Some(line_ref) = page_ref.lines.get(line) else {
            return 0;
        };
        let viewport_center_x = self.viewport_offset.x.saturating_add(viewport.width / 2);
        let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
        let target_x = viewport_center_x
            .saturating_sub(page_left)
            .min(page_layout.bitmap_width);

        line_ref
            .glyphs
            .iter()
            .enumerate()
            .min_by_key(|(_, glyph)| {
                project_pdf_center_x_to_page(glyph.bbox, page_ref.bbox, page_layout)
                    .abs_diff(target_x)
            })
            .map(|(glyph_index, _)| glyph_index)
            .unwrap_or(0)
    }

    fn clamp_text_cursor(&self, cursor: TextCursor) -> TextCursor {
        if self.document.pages.is_empty() {
            return TextCursor::default();
        }

        let page = cursor.page.min(self.document.pages.len() - 1);
        let page_ref = &self.document.pages[page];
        if page_ref.lines.is_empty() {
            return TextCursor {
                page,
                line: 0,
                glyph: 0,
            };
        }

        let line = cursor.line.min(page_ref.lines.len() - 1);
        let glyph_count = page_ref.lines[line].glyphs.len();
        let glyph = if glyph_count == 0 {
            0
        } else {
            cursor.glyph.min(glyph_count - 1)
        };

        TextCursor { page, line, glyph }
    }

    fn line_glyph_count(&self, page: usize, line: usize) -> usize {
        self.document
            .pages
            .get(page)
            .and_then(|page| page.lines.get(line))
            .map(|line| line.glyphs.len())
            .unwrap_or(0)
    }

    fn first_non_whitespace_glyph(&self, page: usize, line: usize) -> usize {
        self.document
            .pages
            .get(page)
            .and_then(|page| page.lines.get(line))
            .and_then(|line| {
                line.glyphs
                    .iter()
                    .position(|glyph| !glyph.ch.is_whitespace())
            })
            .unwrap_or(0)
    }

    fn next_word_start_cursor(&self, cursor: TextCursor) -> TextCursor {
        let mut cursor = self.clamp_text_cursor(cursor);

        if self
            .char_at_text_cursor(cursor)
            .map(is_word_char)
            .unwrap_or(false)
        {
            while let Some(next) = self.next_text_cursor(cursor) {
                if next.page != cursor.page || next.line != cursor.line {
                    cursor = next;
                    break;
                }
                cursor = next;
                if !self
                    .char_at_text_cursor(cursor)
                    .map(is_word_char)
                    .unwrap_or(false)
                {
                    break;
                }
            }
        }

        while !self
            .char_at_text_cursor(cursor)
            .map(is_word_char)
            .unwrap_or(false)
        {
            let Some(next) = self.next_text_cursor(cursor) else {
                return cursor;
            };
            cursor = next;
        }

        cursor
    }

    fn previous_word_start_cursor(&self, cursor: TextCursor) -> TextCursor {
        let mut cursor = self.clamp_text_cursor(cursor);
        while let Some(previous) = self.previous_text_cursor(cursor) {
            cursor = previous;
            if self
                .char_at_text_cursor(cursor)
                .map(is_word_char)
                .unwrap_or(false)
            {
                break;
            }
        }

        while let Some(previous) = self.previous_text_cursor(cursor) {
            if !self
                .char_at_text_cursor(previous)
                .map(is_word_char)
                .unwrap_or(false)
            {
                break;
            }
            cursor = previous;
        }

        cursor
    }

    fn next_text_cursor(&self, cursor: TextCursor) -> Option<TextCursor> {
        let cursor = self.clamp_text_cursor(cursor);
        let page = self.document.pages.get(cursor.page)?;
        let line = page.lines.get(cursor.line)?;
        if cursor.glyph + 1 < line.glyphs.len() {
            return Some(TextCursor {
                glyph: cursor.glyph + 1,
                ..cursor
            });
        }

        if cursor.line + 1 < page.lines.len() {
            return Some(self.clamp_text_cursor(TextCursor {
                line: cursor.line + 1,
                glyph: 0,
                ..cursor
            }));
        }

        if cursor.page + 1 < self.document.pages.len() {
            return Some(self.clamp_text_cursor(TextCursor {
                page: cursor.page + 1,
                line: 0,
                glyph: 0,
            }));
        }

        None
    }

    fn previous_text_cursor(&self, cursor: TextCursor) -> Option<TextCursor> {
        let cursor = self.clamp_text_cursor(cursor);
        if cursor.glyph > 0 {
            return Some(TextCursor {
                glyph: cursor.glyph - 1,
                ..cursor
            });
        }

        if cursor.line > 0 {
            let previous_line = cursor.line - 1;
            return Some(
                self.clamp_text_cursor(TextCursor {
                    line: previous_line,
                    glyph: self
                        .line_glyph_count(cursor.page, previous_line)
                        .saturating_sub(1),
                    ..cursor
                }),
            );
        }

        if cursor.page > 0 {
            let previous_page = cursor.page - 1;
            let previous_line = self
                .document
                .pages
                .get(previous_page)
                .map(|page| page.lines.len().saturating_sub(1))
                .unwrap_or(0);
            return Some(
                self.clamp_text_cursor(TextCursor {
                    page: previous_page,
                    line: previous_line,
                    glyph: self
                        .line_glyph_count(previous_page, previous_line)
                        .saturating_sub(1),
                }),
            );
        }

        None
    }

    fn char_at_text_cursor(&self, cursor: TextCursor) -> Option<char> {
        self.document
            .pages
            .get(cursor.page)
            .and_then(|page| page.lines.get(cursor.line))
            .and_then(|line| line.glyphs.get(cursor.glyph))
            .map(|glyph| glyph.ch)
    }

    fn next_line_cursor(&self, cursor: TextCursor) -> TextCursor {
        let cursor = self.clamp_text_cursor(cursor);
        let Some(page) = self.document.pages.get(cursor.page) else {
            return cursor;
        };

        if cursor.line + 1 < page.lines.len() {
            return self.clamp_text_cursor(TextCursor {
                line: cursor.line + 1,
                ..cursor
            });
        }

        let next_page = (cursor.page + 1).min(self.document.pages.len().saturating_sub(1));
        self.clamp_text_cursor(TextCursor {
            page: next_page,
            line: 0,
            glyph: cursor.glyph,
        })
    }

    fn previous_line_cursor(&self, cursor: TextCursor) -> TextCursor {
        let cursor = self.clamp_text_cursor(cursor);
        if cursor.line > 0 {
            return self.clamp_text_cursor(TextCursor {
                line: cursor.line - 1,
                ..cursor
            });
        }

        if cursor.page == 0 {
            return cursor;
        }

        let previous_page = cursor.page - 1;
        let previous_line = self
            .document
            .pages
            .get(previous_page)
            .map(|page| page.lines.len().saturating_sub(1))
            .unwrap_or(0);
        self.clamp_text_cursor(TextCursor {
            page: previous_page,
            line: previous_line,
            glyph: cursor.glyph,
        })
    }

    fn focus_text_cursor(&mut self, cursor: TextCursor) {
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let Some(page_layout) = layout.pages.get(cursor.page).copied() else {
            return;
        };
        let page = &self.document.pages[cursor.page];
        let line_bbox = page.lines.get(cursor.line).map(|line| line.bbox);
        let focus_bbox = page
            .lines
            .get(cursor.line)
            .and_then(|line| line.glyphs.get(cursor.glyph).or_else(|| line.glyphs.last()))
            .map(|glyph| glyph.bbox)
            .or(line_bbox)
            .unwrap_or(page.bbox);
        let focus_x = project_pdf_center_x_to_page(focus_bbox, page.bbox, page_layout);
        let focus_y = project_pdf_center_y_to_page(focus_bbox, page.bbox, page_layout);
        let page_left = page_left_px(viewport.width, page_layout.bitmap_width);

        self.viewport_offset.x = page_left
            .saturating_add(focus_x)
            .saturating_sub(viewport.width / 2);
        self.viewport_offset.y = page_layout
            .doc_y
            .saturating_add(focus_y)
            .saturating_sub(viewport.height / 2);
        self.clamp_viewport_offset_with(&layout, viewport);
        self.bump_render_nonce();
    }

    fn cycle_image_focus(&mut self, direction: isize) {
        self.count_buffer.clear();
        self.focused_ref = None;
        let current_page = self.cursor_page();
        let targets = self
            .document
            .pages
            .iter()
            .enumerate()
            .flat_map(|(page_index, page)| {
                (0..page.images.len()).map(move |image_index| (page_index, image_index))
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            self.status = "document has no images".to_string();
            return;
        }

        let target_index = match self
            .focused_image
            .and_then(|focused| targets.iter().position(|target| *target == focused))
        {
            Some(current) if direction < 0 => current.checked_sub(1).unwrap_or(targets.len() - 1),
            Some(current) => (current + 1) % targets.len(),
            None if direction < 0 => targets
                .iter()
                .rposition(|(page, _)| *page <= current_page)
                .unwrap_or(targets.len() - 1),
            None => targets
                .iter()
                .position(|(page, _)| *page >= current_page)
                .unwrap_or(0),
        };
        let (page_index, image_index) = targets[target_index];
        let page_image_count = self.document.pages[page_index].images.len();
        let image = &self.document.pages[page_index].images[image_index];
        let (bbox, pixel_width, pixel_height) = (image.bbox, image.pixel_width, image.pixel_height);
        self.focused_image = Some((page_index, image_index));
        self.pending_image_copy = None;
        self.text_cursor = None;
        self.focus_bbox(page_index, bbox);
        self.status = format!(
            "image {}/{} on page {} | {}x{} px | Tab next | Shift-Tab prev | y copy | Esc text",
            image_index + 1,
            page_image_count,
            page_index + 1,
            pixel_width,
            pixel_height
        );
    }

    fn clear_image_focus(&mut self) {
        self.focused_ref = None;
        self.focused_image = None;
        self.pending_image_copy = None;
        self.status = self.default_status();
        self.bump_render_nonce();
    }

    fn request_image_copy(&mut self) {
        self.pending_image_copy = self.focused_image;
        self.status = "copying image...".to_string();
    }

    fn focus_bbox(&mut self, page_index: usize, bbox: PdfRect) {
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let Some(page_layout) = layout.pages.get(page_index).copied() else {
            return;
        };
        let page = &self.document.pages[page_index];
        let focus_x = project_pdf_center_x_to_page(bbox, page.bbox, page_layout);
        let focus_y = project_pdf_center_y_to_page(bbox, page.bbox, page_layout);
        let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
        self.viewport_offset.x = page_left
            .saturating_add(focus_x)
            .saturating_sub(viewport.width / 2);
        self.viewport_offset.y = page_layout
            .doc_y
            .saturating_add(focus_y)
            .saturating_sub(viewport.height / 2);
        self.clamp_viewport_offset_with(&layout, viewport);
        self.bump_render_nonce();
    }

    fn visual_status(&self) -> String {
        let cursor = self.current_text_cursor();
        match self.mode {
            Mode::Visual => format!(
                "visual: p{} line {} char {} | y copy | Esc exit",
                cursor.page + 1,
                cursor.line + 1,
                cursor.glyph + 1
            ),
            Mode::VisualLine => format!(
                "visual line: p{} line {} | y copy | Esc exit",
                cursor.page + 1,
                cursor.line + 1
            ),
            Mode::VisualBlock => format!(
                "visual block: p{} line {} char {} | y copy | Esc exit",
                cursor.page + 1,
                cursor.line + 1,
                cursor.glyph + 1
            ),
            _ => self.default_status(),
        }
    }

    fn visual_selection_ranges(&self) -> Vec<TextSelectionRange> {
        let Some(anchor) = self.visual_anchor else {
            return Vec::new();
        };
        if !matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            return Vec::new();
        }

        let start = self
            .clamp_text_cursor(anchor)
            .min(self.current_text_cursor());
        let end = self
            .clamp_text_cursor(anchor)
            .max(self.current_text_cursor());
        let mut ranges = Vec::new();

        for page_index in start.page..=end.page {
            let Some(page) = self.document.pages.get(page_index) else {
                continue;
            };
            if page.lines.is_empty() {
                continue;
            }

            let first_line = if page_index == start.page {
                start.line
            } else {
                0
            };
            let last_line = if page_index == end.page {
                end.line.min(page.lines.len() - 1)
            } else {
                page.lines.len() - 1
            };

            for line_index in first_line..=last_line {
                let glyph_count = page.lines[line_index].glyphs.len();
                if glyph_count == 0 {
                    ranges.push(TextSelectionRange {
                        page: page_index,
                        line: line_index,
                        start_glyph: 0,
                        end_glyph: 0,
                    });
                    continue;
                }

                let (start_glyph, end_glyph) = if self.mode == Mode::VisualLine {
                    (0, glyph_count - 1)
                } else if self.mode == Mode::VisualBlock
                    && start.page == end.page
                    && page_index == start.page
                {
                    let col_start = start.glyph.min(end.glyph).min(glyph_count - 1);
                    let col_end = start.glyph.max(end.glyph).min(glyph_count - 1);
                    (col_start, col_end)
                } else if start.page == end.page && start.line == end.line {
                    (
                        start.glyph.min(glyph_count - 1),
                        end.glyph.min(glyph_count - 1),
                    )
                } else if page_index == start.page && line_index == start.line {
                    (start.glyph.min(glyph_count - 1), glyph_count - 1)
                } else if page_index == end.page && line_index == end.line {
                    (0, end.glyph.min(glyph_count - 1))
                } else {
                    (0, glyph_count - 1)
                };

                ranges.push(TextSelectionRange {
                    page: page_index,
                    line: line_index,
                    start_glyph,
                    end_glyph,
                });
            }
        }

        ranges
    }

    fn visual_selected_text(&self) -> Option<String> {
        let ranges = self.visual_selection_ranges();
        if ranges.is_empty() {
            return None;
        }

        Some(
            ranges
                .into_iter()
                .map(|range| self.text_for_selection_range(range))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    fn text_for_selection_range(&self, range: TextSelectionRange) -> String {
        let Some(line) = self
            .document
            .pages
            .get(range.page)
            .and_then(|page| page.lines.get(range.line))
        else {
            return String::new();
        };
        if line.glyphs.is_empty() {
            return String::new();
        }

        let start = range.start_glyph.min(line.glyphs.len() - 1);
        let end = range.end_glyph.min(line.glyphs.len() - 1);
        line.glyphs[start.min(end)..=start.max(end)]
            .iter()
            .map(|glyph| glyph.ch)
            .collect()
    }

    fn selection_range_bounds(&self, range: TextSelectionRange) -> Option<PdfRect> {
        let line = self.document.pages.get(range.page)?.lines.get(range.line)?;
        if line.glyphs.is_empty() {
            return Some(line.bbox);
        }

        let start = range.start_glyph.min(line.glyphs.len() - 1);
        let end = range.end_glyph.min(line.glyphs.len() - 1);
        let mut glyphs = line.glyphs[start.min(end)..=start.max(end)].iter();
        let first = glyphs.next()?;
        let mut min_x = first.bbox.x;
        let mut min_y = first.bbox.y;
        let mut max_x = first.bbox.x + first.bbox.width;
        let mut max_y = first.bbox.y + first.bbox.height;

        for glyph in glyphs {
            min_x = min_x.min(glyph.bbox.x);
            min_y = min_y.min(glyph.bbox.y);
            max_x = max_x.max(glyph.bbox.x + glyph.bbox.width);
            max_y = max_y.max(glyph.bbox.y + glyph.bbox.height);
        }

        Some(PdfRect::new(min_x, min_y, max_x - min_x, max_y - min_y))
    }

    fn handle_mark_mode(&mut self, key: KeyEvent, set_mark: bool) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.status = self.default_status();
            }
            KeyCode::Char(ch) => {
                if set_mark {
                    self.marks.insert(
                        ch,
                        ViewMark {
                            viewport_offset: self.viewport_offset,
                            zoom_percent: self.zoom_percent,
                        },
                    );
                    self.status = format!("mark '{ch}' set");
                } else if let Some(mark) = self.marks.get(&ch).copied() {
                    let origin = self.current_navigation_mark();
                    self.focused_ref = None;
                    self.focused_image = None;
                    self.text_cursor = None;
                    self.zoom_percent = mark.zoom_percent;
                    self.viewport_offset = mark.viewport_offset;
                    let viewport = self.viewport();
                    let layout = self.document_layout_for(viewport);
                    self.clamp_viewport_offset_with(&layout, viewport);
                    self.bump_render_nonce();
                    self.record_completed_jump(origin);
                    self.status = format!("jumped to mark '{ch}'");
                } else {
                    self.status = format!("mark '{ch}' not set");
                }
                self.mode = Mode::Normal;
            }
            _ => {}
        }
    }

    fn handle_presentation_mode(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::F(5) => self.exit_presentation_mode(),
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Right
            | KeyCode::Down
            | KeyCode::PageDown
            | KeyCode::Enter
            | KeyCode::Char(' ')
            | KeyCode::Char('l')
            | KeyCode::Char('j') => self.advance_presentation(1),
            KeyCode::Left
            | KeyCode::Up
            | KeyCode::PageUp
            | KeyCode::Backspace
            | KeyCode::Char('h')
            | KeyCode::Char('k') => self.advance_presentation(-1),
            _ => {}
        }
    }

    fn handle_count_prefix(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char(ch) if ch.is_ascii_digit() => {
                if ch == '0' && self.count_buffer.is_empty() {
                    return false;
                }
                self.count_buffer.push(ch);
                self.status = self.count_status();
                true
            }
            _ => false,
        }
    }

    fn submit_search(&mut self) {
        self.matches = self.index.search(&self.search_input);
        self.active_match = self.preferred_match_index();
        self.highlight_search = true;
        self.mode = Mode::Normal;
        self.bump_render_nonce();

        if let Some(active) = self.active_match {
            self.jump_to_match(active);
        }

        self.status = self.search_summary();
    }

    fn advance_match(&mut self, forward: bool) {
        if self.matches.is_empty() {
            self.status = "no active search".to_string();
            return;
        }

        let next_index = match self.active_match {
            Some(current) if forward => (current + 1) % self.matches.len(),
            Some(current) => (current + self.matches.len() - 1) % self.matches.len(),
            None => 0,
        };

        self.active_match = Some(next_index);
        self.highlight_search = true;
        self.bump_render_nonce();
        self.jump_to_match(next_index);
        self.status = self.search_summary();
    }

    fn clear_search_highlight_and_reset(&mut self) {
        if self.highlight_search || self.mode == Mode::Search {
            self.highlight_search = false;
        }
        self.mode = Mode::Normal;
        self.follow_input.clear();
        self.follow_hints.clear();
        self.follow_cluster_rotations.clear();
        self.bump_render_nonce();
        self.visual_anchor = None;
        self.focused_ref = None;
        self.text_cursor = None;
        self.pending_g = false;
        self.count_buffer.clear();
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn jump_to_match(&mut self, match_index: usize) {
        if let Some(search_match) = self.matches.get(match_index).cloned() {
            let origin = self.current_navigation_mark();
            self.move_to(search_match.page, search_match.line);
            self.recenter_viewport_on_match(&search_match);
            self.record_completed_jump(origin);
        }
    }

    fn preferred_match_index(&self) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }

        let current_page = self.cursor_page();

        self.matches
            .iter()
            .enumerate()
            .min_by_key(|(_, matched)| {
                let page_distance = matched.page.abs_diff(current_page);
                let page_penalty = if matched.page == current_page { 0 } else { 1 };
                (page_penalty, page_distance, matched.line)
            })
            .map(|(index, _)| index)
    }

    fn pan_horizontal_by_count(&mut self, direction: i32) {
        let count = self.take_count_or_one();
        let step = VIEWPORT_PAN_STEP_PX.saturating_mul(count);
        self.pan_horizontal(if direction >= 0 {
            step as i32
        } else {
            -(step as i32)
        });
    }

    fn pan_vertical_by_count(&mut self, direction: i32) {
        let count = self.take_count_or_one();
        let step = VIEWPORT_PAN_STEP_PX.saturating_mul(count);
        self.pan_vertical(if direction >= 0 {
            step as i32
        } else {
            -(step as i32)
        });
    }

    fn pan_by_viewport_fraction(&mut self, direction: i32, denominator: u32) {
        let viewport = self.viewport();
        let count = self.take_count_or_one();
        let step = (viewport.height / denominator.max(1)).saturating_mul(count);
        self.pan_vertical(if direction >= 0 {
            step as i32
        } else {
            -(step as i32)
        });
    }

    fn handle_gg(&mut self) {
        if self.pending_g {
            let page = if self.count_buffer.is_empty() {
                0
            } else {
                self.take_count_or_one().saturating_sub(1) as usize
            };
            self.pending_g = false;
            let origin = self.current_navigation_mark();
            self.move_to(page, 0);
            self.record_completed_jump(origin);
            return;
        }

        self.pending_g = true;
        self.status = if self.count_buffer.is_empty() {
            "g".to_string()
        } else {
            format!("{}g", self.count_buffer)
        };
    }

    fn move_to_last_page(&mut self) {
        self.count_buffer.clear();
        let last_page = self.document.page_count().saturating_sub(1);
        let origin = self.current_navigation_mark();
        self.move_to(last_page, 0);
        self.record_completed_jump(origin);
    }

    fn move_to(&mut self, page: usize, line: usize) {
        self.focused_ref = None;
        self.focused_image = None;
        self.pending_image_copy = None;
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let page_index = page.min(self.document.page_count().saturating_sub(1));
        let Some(page_layout) = layout.pages.get(page_index).copied() else {
            return;
        };
        let page = &self.document.pages[page_index];
        let line_index = line.min(page.lines.len().saturating_sub(1));
        let focus_y = page
            .lines
            .get(line_index)
            .map(|line| line_center_y_px(line.bbox, page.bbox, page_layout))
            .unwrap_or(page_layout.bitmap_height / 2);

        self.viewport_offset.y = page_layout
            .doc_y
            .saturating_add(focus_y)
            .saturating_sub(viewport.height / 2)
            .min(self.max_scroll_y_for(&layout, viewport));
        self.clamp_viewport_offset_with(&layout, viewport);
        self.text_cursor = Some(self.clamp_text_cursor(TextCursor {
            page: page_index,
            line: line_index,
            glyph: 0,
        }));
        self.count_buffer.clear();
        self.pending_g = false;
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn adjust_zoom(&mut self, delta_percent: i16) {
        self.focused_ref = None;
        let viewport = self.viewport();
        let old_layout = self.document_layout_for(viewport);
        let current_page = self
            .cursor_page()
            .min(self.document.page_count().saturating_sub(1));
        let old_page_layout = old_layout.pages.get(current_page).copied();
        let old_center_x = self.viewport_offset.x.saturating_add(viewport.width / 2);
        let old_center_y = self.viewport_offset.y.saturating_add(viewport.height / 2);

        let next = (self.zoom_percent as i16 + delta_percent).clamp(25, 400);
        self.zoom_percent = next as u16;

        let new_layout = self.document_layout_for(viewport);
        if let (Some(old_page_layout), Some(new_page_layout)) =
            (old_page_layout, new_layout.pages.get(current_page).copied())
        {
            let old_page_left = page_left_px(viewport.width, old_page_layout.bitmap_width);
            let new_page_left = page_left_px(viewport.width, new_page_layout.bitmap_width);
            let old_relative_x =
                relative_position(old_center_x, old_page_left, old_page_layout.bitmap_width);
            let old_relative_y = relative_position(
                old_center_y,
                old_page_layout.doc_y,
                old_page_layout.bitmap_height,
            );
            let new_center_x = new_page_left.saturating_add(
                (old_relative_x * new_page_layout.bitmap_width as f32).round() as u32,
            );
            let new_center_y = new_page_layout.doc_y.saturating_add(
                (old_relative_y * new_page_layout.bitmap_height as f32).round() as u32,
            );

            self.viewport_offset.x = new_center_x.saturating_sub(viewport.width / 2);
            self.viewport_offset.y = new_center_y.saturating_sub(viewport.height / 2);
        }

        self.clamp_viewport_offset_with(&new_layout, viewport);
        self.bump_render_nonce();
        self.text_cursor = None;
        self.status = self.default_status();
    }

    fn adjust_zoom_at_mouse(&mut self, mouse: MouseEvent, delta_percent: i16) {
        self.focused_ref = None;
        let viewport = self.viewport();
        let old_layout = self.document_layout_for(viewport);
        let mouse_x = mouse
            .column
            .saturating_sub(viewport.area.x)
            .min(viewport.area.width);
        let mouse_y = mouse
            .row
            .saturating_sub(viewport.area.y)
            .min(viewport.area.height);
        let anchor_x = self
            .viewport_offset
            .x
            .saturating_add(u32::from(mouse_x) * u32::from(viewport.cell.width));
        let anchor_y = self
            .viewport_offset
            .y
            .saturating_add(u32::from(mouse_y) * u32::from(viewport.cell.height));
        let current_page = current_page_for_scroll(&old_layout, anchor_y, 1)
            .min(self.document.page_count().saturating_sub(1));
        let old_page_layout = old_layout.pages.get(current_page).copied();

        let next = (self.zoom_percent as i16 + delta_percent).clamp(25, 400);
        self.zoom_percent = next as u16;

        let new_layout = self.document_layout_for(viewport);
        if let (Some(old_page_layout), Some(new_page_layout)) =
            (old_page_layout, new_layout.pages.get(current_page).copied())
        {
            let old_page_left = page_left_px(viewport.width, old_page_layout.bitmap_width);
            let new_page_left = page_left_px(viewport.width, new_page_layout.bitmap_width);
            let relative_x =
                relative_position(anchor_x, old_page_left, old_page_layout.bitmap_width);
            let relative_y = relative_position(
                anchor_y,
                old_page_layout.doc_y,
                old_page_layout.bitmap_height,
            );
            let new_anchor_x = new_page_left
                .saturating_add((relative_x * new_page_layout.bitmap_width as f32).round() as u32);
            let new_anchor_y = new_page_layout
                .doc_y
                .saturating_add((relative_y * new_page_layout.bitmap_height as f32).round() as u32);

            self.viewport_offset.x =
                new_anchor_x.saturating_sub(u32::from(mouse_x) * u32::from(viewport.cell.width));
            self.viewport_offset.y =
                new_anchor_y.saturating_sub(u32::from(mouse_y) * u32::from(viewport.cell.height));
        }

        self.clamp_viewport_offset_with(&new_layout, viewport);
        self.bump_render_nonce();
        self.text_cursor = None;
        self.status = self.default_status();
    }

    fn reset_zoom(&mut self) {
        self.focused_ref = None;
        self.zoom_percent = 100;
        self.viewport_offset = ViewportOffset::default();
        self.text_cursor = None;
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn toggle_dark_mode(&mut self) {
        self.dark_mode = !self.dark_mode;
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn pan_horizontal(&mut self, delta: i32) {
        if self.presentation_page.is_some() {
            return;
        }

        self.focused_ref = None;
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        self.viewport_offset.x = offset_with_delta(
            self.viewport_offset.x,
            delta,
            self.max_scroll_x_for(&layout, viewport),
        );
        self.text_cursor = None;
        self.count_buffer.clear();
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn pan_vertical(&mut self, delta: i32) {
        if self.presentation_page.is_some() {
            return;
        }

        self.focused_ref = None;
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        self.viewport_offset.y = offset_with_delta(
            self.viewport_offset.y,
            delta,
            self.max_scroll_y_for(&layout, viewport),
        );
        self.text_cursor = None;
        self.count_buffer.clear();
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn mouse_vertical_scroll_step(&self) -> u32 {
        let viewport = self.viewport();
        u32::from(viewport.cell.height) * MOUSE_SCROLL_ROWS
    }

    fn mouse_horizontal_scroll_step(&self) -> u32 {
        let viewport = self.viewport();
        u32::from(viewport.cell.width) * MOUSE_SCROLL_COLUMNS
    }

    pub fn update_viewport(&mut self, viewport: ViewportPixels) {
        self.viewport = Some(viewport);
        let layout = self.document_layout_for(viewport);
        self.clamp_viewport_offset_with(&layout, viewport);
        if self.mode == Mode::Follow {
            self.follow_hints = self.build_follow_hints();
        }
        if matches!(self.mode, Mode::Normal | Mode::Presentation) {
            self.status = self.default_status();
        }
    }

    fn clamp_viewport_offset_with(&mut self, layout: &DocumentLayout, viewport: ViewportPixels) {
        self.viewport_offset.x = self
            .viewport_offset
            .x
            .min(self.max_scroll_x_for(layout, viewport));
        self.viewport_offset.y = self
            .viewport_offset
            .y
            .min(self.max_scroll_y_for(layout, viewport));
    }

    fn recenter_viewport_on_match(&mut self, search_match: &SearchMatch) {
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let Some(page_layout) = layout.pages.get(search_match.page).copied() else {
            return;
        };
        let page = &self.document.pages[search_match.page];
        let focus_bbox = self
            .index
            .selection_bounds_for_match(search_match)
            .unwrap_or_else(|| page.lines[search_match.line].bbox);
        let focus_center_x = project_pdf_center_x_to_page(focus_bbox, page.bbox, page_layout);
        let focus_center_y = project_pdf_center_y_to_page(focus_bbox, page.bbox, page_layout);
        let page_left = page_left_px(viewport.width, page_layout.bitmap_width);

        self.viewport_offset.x = page_left
            .saturating_add(focus_center_x)
            .saturating_sub(viewport.width / 2);
        self.viewport_offset.y = page_layout
            .doc_y
            .saturating_add(focus_center_y)
            .saturating_sub(viewport.height / 2);
        self.clamp_viewport_offset_with(&layout, viewport);
        self.bump_render_nonce();
    }

    fn enter_follow_mode(&mut self) {
        self.follow_input.clear();
        self.follow_hints = self.build_follow_hints();
        self.follow_cluster_rotations.clear();
        if self.follow_hints.is_empty() {
            self.status = "no visible links".to_string();
            return;
        }

        self.mode = Mode::Follow;
        self.bump_render_nonce();
        self.status = self.follow_status();
    }

    fn maybe_activate_follow_hint(&mut self) {
        let matches = self
            .rotated_visible_follow_hints_global()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();

        if matches.is_empty() {
            self.status = format!("follow: {} (no match)", self.follow_input);
            return;
        }

        if let Some(exact) = matches
            .iter()
            .find(|hint| hint.label == self.follow_input)
            .cloned()
        {
            self.activate_follow_hint(exact);
        }
    }

    fn rotate_follow_hints(&mut self) {
        let matching = self
            .follow_hints
            .iter()
            .filter(|hint| hint.label.starts_with(&self.follow_input))
            .collect::<Vec<_>>();
        let groups = build_follow_overlap_groups(&matching);
        let mut changed = false;

        for group in groups {
            if group.len() <= 1 {
                continue;
            }

            let key = follow_cluster_key(matching[group[0]]);
            let entry = self.follow_cluster_rotations.entry(key).or_insert(0);
            *entry = (*entry + 1) % group.len();
            changed = true;
        }

        if changed {
            self.bump_render_nonce();
        }
    }

    fn activate_follow_hint(&mut self, hint: FollowHint) {
        let Some(link) = self
            .document
            .pages
            .get(hint.page)
            .and_then(|page| page.links.get(hint.link_index))
            .cloned()
        else {
            self.status = "link target unavailable".to_string();
            self.mode = Mode::Normal;
            self.follow_input.clear();
            self.follow_hints.clear();
            self.follow_cluster_rotations.clear();
            return;
        };

        self.mode = Mode::Normal;
        self.follow_input.clear();
        self.follow_hints.clear();
        self.follow_cluster_rotations.clear();
        self.bump_render_nonce();

        match link.target {
            LinkTarget::LocalDestination { page, x, y, .. } => {
                let origin = self.current_navigation_mark();
                self.jump_to_link_destination(page, x, y);
                self.record_completed_jump(origin);
                self.status = self.default_status();
            }
            LinkTarget::ExternalUri(uri) => {
                self.status = if open_external_uri(&uri).is_ok() {
                    format!("opened {uri}")
                } else {
                    format!("failed to open {uri}")
                };
            }
        }
    }

    fn jump_to_link_destination(&mut self, page_index: usize, x: Option<f32>, y: Option<f32>) {
        self.focused_ref = None;
        self.focused_image = None;
        self.text_cursor = None;
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let Some(page_layout) = layout.pages.get(page_index).copied() else {
            return;
        };
        let page = &self.document.pages[page_index];
        let page_left = page_left_px(viewport.width, page_layout.bitmap_width);
        let target_x = x
            .map(|value| {
                ((value / page.bbox.width.max(1.0)) * page_layout.bitmap_width as f32) as u32
            })
            .unwrap_or(page_layout.bitmap_width / 2);
        let target_y = y
            .map(|value| {
                ((page.bbox.height - value).max(0.0) / page.bbox.height.max(1.0)
                    * page_layout.bitmap_height as f32) as u32
            })
            .unwrap_or(0);

        self.viewport_offset.x = page_left
            .saturating_add(target_x)
            .saturating_sub(viewport.width / 2);
        self.viewport_offset.y = page_layout
            .doc_y
            .saturating_add(target_y)
            .saturating_sub(viewport.height / 2);
        self.clamp_viewport_offset_with(&layout, viewport);
        self.bump_render_nonce();
    }

    fn enter_presentation_mode(&mut self) {
        self.presentation_page = Some(self.cursor_page());
        self.mode = Mode::Presentation;
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn exit_presentation_mode(&mut self) {
        let Some(page_index) = self.presentation_page.take() else {
            return;
        };

        self.mode = Mode::Normal;
        self.move_to(page_index, 0);
        self.bump_render_nonce();
    }

    fn advance_presentation(&mut self, delta: isize) {
        let Some(current) = self.presentation_page else {
            return;
        };

        let max_page = self.document.page_count().saturating_sub(1) as isize;
        let next = (current as isize + delta).clamp(0, max_page) as usize;
        self.presentation_page = Some(next);
        self.bump_render_nonce();
        self.status = self.default_status();
    }

    fn build_follow_hints(&self) -> Vec<FollowHint> {
        let viewport = self.viewport();
        let layout = self.document_layout_for(viewport);
        let plans = build_visible_page_plans(&layout, viewport, self.viewport_offset());
        let mut hints = Vec::new();

        for plan in plans {
            let page = &self.document.pages[plan.page_index];
            for (link_index, link) in page.links.iter().enumerate() {
                if let Some(area) = project_link_to_cells(plan, page.bbox, link, viewport.cell) {
                    hints.push((plan.page_index, link_index, area));
                }
            }
        }

        generate_hint_labels(hints.len())
            .into_iter()
            .zip(hints)
            .map(|(label, (page, link_index, area))| FollowHint {
                label,
                page,
                link_index,
                area,
            })
            .collect()
    }

    fn take_count_or_one(&mut self) -> u32 {
        let count = self.count_buffer.parse::<u32>().unwrap_or(1).max(1);
        self.count_buffer.clear();
        count
    }

    fn max_scroll_x_for(&self, layout: &DocumentLayout, viewport: ViewportPixels) -> u32 {
        layout
            .pages
            .iter()
            .map(|page| page.bitmap_width.saturating_sub(viewport.width))
            .max()
            .unwrap_or(0)
    }

    fn max_scroll_y_for(&self, layout: &DocumentLayout, viewport: ViewportPixels) -> u32 {
        layout.total_height.saturating_sub(viewport.height)
    }

    fn viewport(&self) -> ViewportPixels {
        self.viewport.unwrap_or(ViewportPixels {
            area: DEFAULT_VIEWPORT_AREA,
            cell: DEFAULT_CELL,
            cell_pixels_known: false,
            width: u32::from(DEFAULT_VIEWPORT_AREA.width) * u32::from(DEFAULT_CELL.width),
            height: u32::from(DEFAULT_VIEWPORT_AREA.height) * u32::from(DEFAULT_CELL.height),
        })
    }

    fn document_layout_for(&self, viewport: ViewportPixels) -> Arc<DocumentLayout> {
        if let Some(cached) = self.layout_cache.borrow().as_ref()
            && cached.doc_generation == self.doc_generation
            && cached.viewport_height == viewport.height
            && cached.zoom_percent == self.zoom_percent
        {
            return Arc::clone(&cached.layout);
        }

        let layout = Arc::new(build_document_layout(
            &self.document,
            viewport,
            self.zoom_factor(),
        ));
        *self.layout_cache.borrow_mut() = Some(CachedDocumentLayout {
            doc_generation: self.doc_generation,
            viewport_height: viewport.height,
            zoom_percent: self.zoom_percent,
            layout: Arc::clone(&layout),
        });
        layout
    }

    fn search_summary(&self) -> String {
        if self.matches.is_empty() {
            if self.search_input.is_empty() {
                return self.default_status();
            }

            return format!("0 matches for /{}", self.search_input);
        }

        let active = self.active_match.unwrap_or(0) + 1;
        format!(
            "match {active}/{} for /{}",
            self.matches.len(),
            self.search_input
        )
    }

    fn count_status(&self) -> String {
        format!("count: {}", self.count_buffer)
    }

    fn follow_status(&self) -> String {
        format!("follow: {}", self.follow_input)
    }

    fn default_status(&self) -> String {
        if let Some(page_index) = self.presentation_page {
            return format!(
                "p{} | page {}/{} | zoom {}% | presentation | click/Space next | Backspace prev | F5/Esc exit",
                page_index + 1,
                page_index + 1,
                self.document.page_count(),
                self.zoom_percent,
            );
        }

        if let Some((page_index, image_index)) = self.focused_image
            && let Some(page) = self.document.pages.get(page_index)
            && let Some(image) = page.images.get(image_index)
        {
            return format!(
                "p{}.image{} | image {}/{} on page {} | {}x{} px",
                page_index + 1,
                image_index + 1,
                image_index + 1,
                page.images.len(),
                page_index + 1,
                image.pixel_width,
                image.pixel_height
            );
        }

        let page = self.cursor_page();
        format!(
            "{} | line {}/{} | zoom {}%",
            self.current_ref(),
            self.cursor_line() + 1,
            self.document.pages[page].lines.len().max(1),
            self.zoom_percent,
        )
    }

    fn bump_render_nonce(&mut self) {
        self.render_nonce = self.render_nonce.wrapping_add(1);
    }
}

impl FileWatchState {
    fn from_session(session: &PdfSession) -> Self {
        let path = session.pdf_path().to_path_buf();
        let last_identity = file_metadata_identity(&path).ok().flatten();
        Self {
            path,
            last_identity,
            last_sha256: session.source_sha256().to_string(),
            last_hash_check: Instant::now(),
        }
    }

    fn should_hash(&self) -> io::Result<bool> {
        Ok(file_metadata_identity(&self.path)? != self.last_identity
            || self.last_hash_check.elapsed() >= Duration::from_secs(1))
    }
}

fn file_metadata_identity(path: &Path) -> io::Result<Option<FileMetadataIdentity>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(FileMetadataIdentity {
            modified: metadata.modified()?,
            size: metadata.len(),
        })),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn offset_with_delta(current: u32, delta: i32, max: u32) -> u32 {
    if delta >= 0 {
        current.saturating_add(delta as u32).min(max)
    } else {
        current.saturating_sub(delta.unsigned_abs()).min(max)
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn validate_mark_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("mark name is required".to_string());
    }
    if name.len() > 64 {
        return Err("mark name must be at most 64 bytes".to_string());
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err("mark name may contain only letters, digits, '.', '_', and '-'".to_string());
    }
    Ok(())
}

fn push_jump_history(history: &mut Vec<NamedMark>, mark: NamedMark) {
    if history.last() == Some(&mark) {
        return;
    }
    history.push(mark);
    if history.len() > JUMP_HISTORY_LIMIT {
        history.remove(0);
    }
}

fn pop_distinct_jump(history: &mut Vec<NamedMark>, current: &NamedMark) -> Option<NamedMark> {
    while let Some(mark) = history.pop() {
        if &mark != current {
            return Some(mark);
        }
    }
    None
}

fn coalesce_axis_i32(current: i32, delta: i32) -> i32 {
    if current == 0 || current.signum() == delta.signum() {
        delta
    } else {
        0
    }
}

fn coalesce_axis_i16(current: i16, delta: i16) -> i16 {
    if current == 0 || current.signum() == delta.signum() {
        delta
    } else {
        0
    }
}

fn coalesce_axis_isize(current: isize, delta: isize) -> isize {
    if current == 0 || current.signum() == delta.signum() {
        delta
    } else {
        0
    }
}

fn page_left_px(viewport_width: u32, page_width: u32) -> u32 {
    viewport_width.saturating_sub(page_width) / 2
}

fn relative_position(center: u32, start: u32, extent: u32) -> f32 {
    if extent == 0 {
        return 0.5;
    }

    center.saturating_sub(start) as f32 / extent as f32
}

fn project_pdf_center_x_to_page(
    bounds: PdfRect,
    page_bbox: PdfRect,
    page_layout: DocumentLayoutPage,
) -> u32 {
    let scale_x = page_layout.bitmap_width as f32 / page_bbox.width.max(1.0);
    ((bounds.x + bounds.width / 2.0) * scale_x)
        .round()
        .clamp(0.0, page_layout.bitmap_width as f32) as u32
}

fn project_pdf_center_y_to_page(
    bounds: PdfRect,
    page_bbox: PdfRect,
    page_layout: DocumentLayoutPage,
) -> u32 {
    let scale_y = page_layout.bitmap_height as f32 / page_bbox.height.max(1.0);
    let projected = (page_bbox.height - (bounds.y + bounds.height / 2.0)).max(0.0) * scale_y;
    projected
        .round()
        .clamp(0.0, page_layout.bitmap_height as f32) as u32
}

fn line_center_y_px(
    line_bbox: PdfRect,
    page_bbox: PdfRect,
    page_layout: DocumentLayoutPage,
) -> u32 {
    project_pdf_center_y_to_page(line_bbox, page_bbox, page_layout)
}

fn project_link_to_cells(
    plan: crate::render::VisiblePagePlan,
    page_bbox: PdfRect,
    link: &PageLink,
    cell: CellPixels,
) -> Option<Rect> {
    let scale_x = plan.bitmap_width as f32 / page_bbox.width.max(1.0);
    let scale_y = plan.bitmap_height as f32 / page_bbox.height.max(1.0);
    let projected_top = (page_bbox.height - (link.bbox.y + link.bbox.height)).max(0.0);
    let projected_bottom = (page_bbox.height - link.bbox.y).max(0.0);

    let left = (link.bbox.x * scale_x).floor() as i32 - plan.crop_x as i32;
    let top = (projected_top * scale_y).floor() as i32 - plan.crop_y as i32;
    let right = ((link.bbox.x + link.bbox.width) * scale_x).ceil() as i32 - plan.crop_x as i32;
    let bottom = (projected_bottom * scale_y).ceil() as i32 - plan.crop_y as i32;

    let clamped_left = left.max(0) as u32;
    let clamped_top = top.max(0) as u32;
    let clipped_right = right.max(0) as u32;
    let clipped_bottom = bottom.max(0) as u32;
    if clamped_left >= clipped_right || clamped_top >= clipped_bottom {
        return None;
    }

    let pixel_x = u32::from(plan.frame_offset_x).saturating_add(clamped_left);
    let pixel_y = u32::from(plan.frame_offset_y).saturating_add(clamped_top);
    let width = clipped_right.saturating_sub(clamped_left).max(1);
    let height = clipped_bottom.saturating_sub(clamped_top).max(1);

    Some(Rect::new(
        plan.placement_col + (pixel_x / u32::from(cell.width.max(1))) as u16,
        plan.placement_row + (pixel_y / u32::from(cell.height.max(1))) as u16,
        ((u32::from(pixel_x as u16 % cell.width.max(1)) + width)
            .div_ceil(u32::from(cell.width.max(1)))) as u16,
        ((u32::from(pixel_y as u16 % cell.height.max(1)) + height)
            .div_ceil(u32::from(cell.height.max(1)))) as u16,
    ))
}

fn build_follow_overlap_groups(hints: &[&FollowHint]) -> Vec<Vec<usize>> {
    if hints.is_empty() {
        return Vec::new();
    }

    let mut groups = Vec::new();
    let mut assigned = vec![false; hints.len()];

    for start in 0..hints.len() {
        if assigned[start] {
            continue;
        }

        let mut group = vec![start];
        let mut shared_rect = follow_hint_badge_rect(hints[start]);
        assigned[start] = true;

        let mut changed = true;
        while changed {
            changed = false;
            for candidate in 0..hints.len() {
                if assigned[candidate] {
                    continue;
                }
                if let Some(intersection) =
                    rect_intersection(shared_rect, follow_hint_badge_rect(hints[candidate]))
                {
                    assigned[candidate] = true;
                    group.push(candidate);
                    shared_rect = intersection;
                    changed = true;
                }
            }
        }

        group.sort_unstable();
        groups.push(group);
    }

    groups
}

fn rotated_follow_hints_by_clusters<'a>(
    hints: &[&'a FollowHint],
    rotations: &HashMap<FollowClusterKey, usize>,
) -> Vec<&'a FollowHint> {
    if hints.is_empty() {
        return Vec::new();
    }

    let overlap_groups = build_follow_overlap_groups(hints);
    let mut ordered = Vec::with_capacity(hints.len());

    for group in overlap_groups {
        if group.len() <= 1 {
            ordered.push(hints[group[0]]);
            continue;
        }

        let key = follow_cluster_key(hints[group[0]]);
        let rotation = rotations.get(&key).copied().unwrap_or(0) % group.len();
        ordered.extend(
            group
                .iter()
                .cycle()
                .skip(rotation)
                .take(group.len())
                .map(|index| hints[*index]),
        );
    }

    ordered
}

fn follow_cluster_key(hint: &FollowHint) -> FollowClusterKey {
    FollowClusterKey {
        page: hint.page,
        first_link_index: hint.link_index,
    }
}

fn rect_intersection(left_rect: Rect, right_rect: Rect) -> Option<Rect> {
    let left = left_rect.x.max(right_rect.x);
    let top = left_rect.y.max(right_rect.y);
    let right = left_rect
        .x
        .saturating_add(left_rect.width)
        .min(right_rect.x.saturating_add(right_rect.width));
    let bottom = left_rect
        .y
        .saturating_add(left_rect.height)
        .min(right_rect.y.saturating_add(right_rect.height));
    if left < right && top < bottom {
        Some(Rect::new(left, top, right - left, bottom - top))
    } else {
        None
    }
}

fn follow_hint_badge_rect(hint: &FollowHint) -> Rect {
    let (width, height) = follow_tag_badge_size(&hint.label);
    Rect::new(hint.area.x, hint.area.y, width as u16, height as u16)
}

fn generate_hint_labels(count: usize) -> Vec<String> {
    let width = hint_label_width(count);
    (0..count)
        .map(|index| label_for_index(index, width))
        .collect()
}

fn hint_label_width(count: usize) -> usize {
    let mut width = 1;
    let mut capacity = 26usize;
    while capacity < count {
        capacity = capacity.saturating_mul(26);
        width += 1;
    }
    width
}

fn label_for_index(mut index: usize, width: usize) -> String {
    let mut bytes = vec![b'a'; width];
    for byte in bytes.iter_mut().rev() {
        *byte = b'a' + (index % 26) as u8;
        index /= 26;
    }
    String::from_utf8(bytes).expect("hint labels contain only ASCII letters")
}

fn open_external_uri(uri: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg(uri);
        command
    };

    #[cfg(target_os = "linux")]
    let mut command = {
        let mut command = Command::new("xdg-open");
        command.arg(uri);
        command
    };

    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", "", uri]);
        command
    };

    command.spawn()?.wait()?;
    Ok(())
}

fn copy_to_system_clipboard(text: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        write_text_to_command("pbcopy", &[], text)
    }

    #[cfg(target_os = "windows")]
    {
        return write_text_to_command("clip", &[], text);
    }

    #[cfg(target_os = "linux")]
    {
        for (program, args) in [
            ("wl-copy", Vec::<&str>::new()),
            ("xclip", vec!["-selection", "clipboard"]),
            ("xsel", vec!["--clipboard", "--input"]),
        ] {
            if write_text_to_command(program, &args, text).is_ok() {
                return Ok(());
            }
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no supported clipboard command found (tried wl-copy, xclip, xsel)",
        ));
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = text;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "clipboard copy is not supported on this platform",
        ))
    }
}

fn copy_image_to_system_clipboard(png: &[u8]) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let path = write_temporary_png(png)?;
        let status = Command::new("osascript")
            .env("TERMPDF_CLIPBOARD_IMAGE", &path)
            .args([
                "-e",
                "set the clipboard to (read (POSIX file (system attribute \"TERMPDF_CLIPBOARD_IMAGE\")) as \u{00ab}class PNGf\u{00bb})",
            ])
            .status();
        let _ = std::fs::remove_file(path);
        require_successful_command("osascript", status)
    }

    #[cfg(target_os = "windows")]
    {
        let path = write_temporary_png(png)?;
        let status = Command::new("powershell.exe")
            .env("TERMPDF_CLIPBOARD_IMAGE", &path)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; $image = [System.Drawing.Image]::FromFile($env:TERMPDF_CLIPBOARD_IMAGE); try { [System.Windows.Forms.Clipboard]::SetImage($image) } finally { $image.Dispose() }",
            ])
            .status();
        let _ = std::fs::remove_file(path);
        require_successful_command("powershell.exe", status)
    }

    #[cfg(target_os = "linux")]
    {
        for (program, args) in [
            ("wl-copy", vec!["--type", "image/png"]),
            ("xclip", vec!["-selection", "clipboard", "-t", "image/png"]),
        ] {
            if write_bytes_to_command(program, &args, png).is_ok() {
                return Ok(());
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no supported image clipboard command found (tried wl-copy, xclip)",
        ))
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = png;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "image clipboard copy is not supported on this platform",
        ))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn write_temporary_png(png: &[u8]) -> io::Result<PathBuf> {
    let timestamp = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0..100 {
        let path = std::env::temp_dir().join(format!(
            "termpdf-clipboard-{}-{timestamp}-{attempt}.png",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(png)?;
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate a temporary image clipboard file",
    ))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn require_successful_command(
    program: &str,
    status: io::Result<std::process::ExitStatus>,
) -> io::Result<()> {
    let status = status?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "clipboard command {program} exited with {status}"
        )))
    }
}

fn write_text_to_command(program: &str, args: &[&str], text: &str) -> io::Result<()> {
    write_bytes_to_command(program, args, text.as_bytes())
}

fn write_bytes_to_command(program: &str, args: &[&str], bytes: &[u8]) -> io::Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .spawn()?;

    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(bytes)?;
    }

    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "clipboard command {program} exited with {status}"
        )))
    }
}

#[cfg(test)]
mod control_protocol_tests {
    use super::*;

    #[test]
    fn navigation_options_have_stable_defaults() {
        let options =
            parse_navigation_options(&json!({"command": "goto", "page_index": 0})).unwrap();
        assert_eq!(options.anchor, 0.40);
        assert_eq!(options.dead_zone, 0.06);
        assert_eq!(options.visual.feedback, Duration::from_secs(1));
        assert_eq!(options.visual.indicator_px, None);
        assert_eq!(options.visual.indicator_opacity, 0.45);
        assert_eq!(options.visual.indicator_color, None);
        assert!(options.snap);
    }

    #[test]
    fn navigation_options_accept_client_overrides() {
        let options = parse_navigation_options(&json!({
            "command": "goto",
            "page_index": 0,
            "anchor": 0.25,
            "dead_zone": 0.1,
            "feedback_ms": 0,
            "indicator_px": 24,
            "indicator_opacity": 0.2,
            "indicator_color": "#e99c26",
            "snap": false,
        }))
        .unwrap();
        assert_eq!(options.anchor, 0.25);
        assert_eq!(options.dead_zone, 0.1);
        assert_eq!(options.visual.feedback, Duration::ZERO);
        assert_eq!(options.visual.indicator_px, Some(IndicatorSize::Fixed(24)));
        assert_eq!(options.visual.indicator_opacity, 0.2);
        assert_eq!(options.visual.indicator_color, Some([0xE9, 0x9C, 0x26]));
        assert!(!options.snap);
    }

    #[test]
    fn navigation_options_reject_invalid_types_and_ranges() {
        for command in [
            json!({"anchor": "left"}),
            json!({"anchor": 1.1}),
            json!({"dead_zone": -0.1}),
            json!({"dead_zone": 0.6}),
            json!({"feedback_ms": -1}),
            json!({"feedback_ms": EXTERNAL_FEEDBACK_MAX_MS + 1}),
            json!({"indicator_px": EXTERNAL_INDICATOR_MIN_PX - 1}),
            json!({"indicator_px": EXTERNAL_INDICATOR_MAX_PX + 1}),
            json!({"indicator_px": 44.0}),
            json!({"indicator_opacity": "bright"}),
            json!({"indicator_opacity": -0.1}),
            json!({"indicator_opacity": 1.1}),
            json!({"snap": "yes"}),
        ] {
            assert!(parse_navigation_options(&command).is_err(), "{command}");
        }
        assert!(
            optional_string(&json!({"expected_generation": 1}), "expected_generation").is_err()
        );
        assert_eq!(
            optional_string(&json!({"expected_generation": null}), "expected_generation").unwrap(),
            None
        );
    }

    #[test]
    fn visual_options_accept_rgb_colors_and_adaptive_sizing() {
        let options = parse_visual_options(&json!({
            "indicator_color": "#E99C26",
            "indicator_px": {
                "relative_to": "cell_height",
                "scale": 2.2,
                "min": 24,
                "max": 64
            }
        }))
        .unwrap();

        assert_eq!(options.indicator_color, Some([0xE9, 0x9C, 0x26]));
        assert_eq!(
            options.indicator_px,
            Some(IndicatorSize::Adaptive {
                scale: 2.2,
                min: 24,
                max: 64
            })
        );

        let lowercase = parse_visual_options(&json!({"indicator_color": "#03a9f4"})).unwrap();
        assert_eq!(lowercase.indicator_color, Some([0x03, 0xA9, 0xF4]));
    }

    #[test]
    fn visual_options_reject_malformed_colors() {
        for color in [
            json!("#03A9F4FF"),
            json!("#03A9F"),
            json!("03A9F4"),
            json!("#03A9FG"),
            json!("#03A9F\u{e9}"),
            json!(0x03A9F4),
            json!(null),
        ] {
            let omitted = color.is_null();
            let parsed = parse_visual_options(&json!({"indicator_color": color.clone()}));
            if omitted {
                assert!(parsed.is_ok(), "null means omitted");
            } else {
                assert!(parsed.is_err(), "{color}");
            }
        }
    }

    #[test]
    fn adaptive_sizing_rules_reject_invalid_fields_and_bounds() {
        for size in [
            json!({"relative_to": "line_height", "scale": 2.2, "min": 24, "max": 64}),
            json!({"relative_to": "cell_height", "scale": 0, "min": 24, "max": 64}),
            json!({"relative_to": "cell_height", "scale": -1, "min": 24, "max": 64}),
            json!({"relative_to": "cell_height", "scale": "2.2", "min": 24, "max": 64}),
            json!({"relative_to": "cell_height", "scale": 2.2, "min": 7, "max": 64}),
            json!({"relative_to": "cell_height", "scale": 2.2, "min": 24, "max": 65}),
            json!({"relative_to": "cell_height", "scale": 2.2, "min": 64, "max": 24}),
            json!({"relative_to": "cell_height", "scale": 2.2, "min": 24.0, "max": 64}),
            json!({"relative_to": "cell_height", "scale": 2.2, "min": 24}),
            json!({"relative_to": "cell_height", "scale": 2.2, "min": 24, "max": 64, "extra": 1}),
            json!({"scale": 2.2, "min": 24, "max": 64}),
            json!({}),
        ] {
            assert!(
                parse_visual_options(&json!({"indicator_px": size})).is_err(),
                "{size}"
            );
        }
    }

    #[test]
    fn indicator_sizes_resolve_and_clamp_safely() {
        let adaptive = IndicatorSize::Adaptive {
            scale: 2.2,
            min: 24,
            max: 64,
        };
        assert_eq!(adaptive.resolve(Some(10)), 24);
        assert_eq!(adaptive.resolve(Some(20)), 44);
        assert_eq!(adaptive.resolve(Some(30)), 64);
        assert_eq!(adaptive.resolve(Some(0)), 44);
        assert_eq!(adaptive.resolve(None), 44);

        let narrow = IndicatorSize::Adaptive {
            scale: 2.2,
            min: 50,
            max: 64,
        };
        assert_eq!(narrow.resolve(None), 50);

        let extreme = IndicatorSize::Adaptive {
            scale: f64::MAX,
            min: 24,
            max: 64,
        };
        assert_eq!(extreme.resolve(Some(u32::MAX)), 64);
        assert_eq!(IndicatorSize::Fixed(24).resolve(None), 24);
        assert_eq!(IndicatorSize::Fixed(24).resolve(Some(200)), 24);
        assert_eq!(IndicatorSize::Fixed(100).resolve(Some(10)), 64);

        let parsed = parse_visual_options(&json!({
            "indicator_px": {
                "relative_to": "cell_height",
                "scale": 1e308,
                "min": 24,
                "max": 64
            }
        }))
        .unwrap();
        assert_eq!(parsed.indicator_px.unwrap().resolve(Some(20)), 64);
    }

    fn private_dir() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        dir
    }

    fn control_pair() -> (
        tempfile::TempDir,
        ControlServer,
        std::os::unix::net::UnixStream,
    ) {
        use std::os::unix::net::UnixStream;
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");
        let client = UnixStream::connect(&path).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        server.poll().expect("accept");
        (dir, server, client)
    }

    fn read_event(client: &mut std::os::unix::net::UnixStream) -> Value {
        use std::io::Read;
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            client.read_exact(&mut byte).expect("read");
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        serde_json::from_slice(&line).expect("json")
    }

    fn run_command(
        app: &mut App,
        server: &mut ControlServer,
        client: &mut std::os::unix::net::UnixStream,
        command: Value,
    ) -> Value {
        let mut line = serde_json::to_vec(&command).expect("json");
        line.push(b'\n');
        client.write_all(&line).expect("write");
        let commands = server.poll().expect("poll");
        assert_eq!(commands.len(), 1);
        handle_control_command(app, server, &commands[0]);
        read_event(client)
    }

    fn test_app() -> App {
        let document = Document {
            outline: Vec::new(),
            pages: vec![crate::document::Page {
                lines: Vec::new(),
                bbox: PdfRect::new(0.0, 0.0, 200.0, 400.0),
                links: Vec::new(),
                images: Vec::new(),
            }],
        };
        App::with_optional_path_and_marks_path(document, None, None, Some("gen-a".to_string()))
    }

    #[test]
    fn goto_command_keeps_omitted_visual_options_at_their_defaults() {
        let mut app = test_app();
        let (_dir, mut server, mut client) = control_pair();
        let response = run_command(
            &mut app,
            &mut server,
            &mut client,
            json!({"command": "goto", "page_index": 0, "x": 100.0, "y": 100.0}),
        );

        assert_eq!(response["event"], "goto");
        assert_eq!(response["ok"], true);
        assert_eq!(response["text_cursor"], false);
        let (_, bounds) = app.external_indicator_bounds().expect("indicator");
        assert!((bounds.width - 44.0).abs() < 0.01, "{bounds:?}");
    }

    #[test]
    fn highlight_command_reports_success_without_moving_the_viewer() {
        let mut app = test_app();
        app.navigate_to_page_point(0, 10.0, 200.0);
        let offset = app.viewport_offset();
        let cursor = app.text_cursor();
        let zoom = app.zoom_percent();
        let (_dir, mut server, mut client) = control_pair();
        let response = run_command(
            &mut app,
            &mut server,
            &mut client,
            json!({
                "command": "highlight",
                "page_index": 0,
                "x": 100.0,
                "y": 300.0,
                "expected_generation": "gen-a",
                "indicator_color": "#E99C26",
                "feedback_ms": 5000
            }),
        );

        assert_eq!(response["event"], "highlight");
        assert_eq!(response["ok"], true);
        assert_eq!(response["generation"], "gen-a");
        assert_eq!(response["page_index"], 0);
        assert!((response["x"].as_f64().unwrap() - 100.0).abs() < 0.01);
        assert!((response["y"].as_f64().unwrap() - 300.0).abs() < 0.01);

        assert_eq!(app.viewport_offset(), offset);
        assert_eq!(app.text_cursor(), cursor);
        assert_eq!(app.zoom_percent(), zoom);
        let (_, bounds) = app.external_indicator_bounds().expect("indicator");
        assert!(bounds.x < 100.0 && bounds.x + bounds.width > 100.0);
        assert!(bounds.y < 300.0 && bounds.y + bounds.height > 300.0);
    }

    #[test]
    fn stale_highlight_is_rejected_before_changing_the_indicator() {
        let mut app = test_app();
        let (_dir, mut server, mut client) = control_pair();
        run_command(
            &mut app,
            &mut server,
            &mut client,
            json!({"command": "highlight", "page_index": 0, "x": 50.0, "y": 50.0}),
        );
        let before = app.external_indicator_bounds().expect("indicator");
        let offset = app.viewport_offset();

        let response = run_command(
            &mut app,
            &mut server,
            &mut client,
            json!({
                "command": "highlight",
                "page_index": 0,
                "x": 150.0,
                "y": 350.0,
                "expected_generation": "gen-b"
            }),
        );

        assert_eq!(response["event"], "stale");
        assert_eq!(response["generation"], "gen-a");
        assert_eq!(app.external_indicator_bounds(), Some(before));
        assert_eq!(app.viewport_offset(), offset);
    }

    #[test]
    fn invalid_highlight_options_are_rejected_before_mutating_state() {
        let mut app = test_app();
        let (_dir, mut server, mut client) = control_pair();
        run_command(
            &mut app,
            &mut server,
            &mut client,
            json!({"command": "highlight", "page_index": 0, "x": 50.0, "y": 50.0}),
        );
        let before = app.external_indicator_bounds().expect("indicator");

        for command in [
            json!({"command": "highlight", "page_index": 0, "x": 150.0, "y": 350.0,
                   "indicator_color": "#E99C2"}),
            json!({"command": "highlight", "page_index": 0, "x": 150.0, "y": 350.0,
                   "indicator_px": {"relative_to": "cell_height", "scale": 2.2,
                                     "min": 64, "max": 24}}),
        ] {
            let response = run_command(&mut app, &mut server, &mut client, command);
            assert_eq!(response["event"], "error");
            assert_eq!(app.external_indicator_bounds(), Some(before));
        }
    }

    #[test]
    fn highlight_is_declined_in_non_normal_modes() {
        let mut app = test_app();
        app.handle_key(KeyEvent::from(KeyCode::Char('/')));
        let (_dir, mut server, mut client) = control_pair();
        let response = run_command(
            &mut app,
            &mut server,
            &mut client,
            json!({"command": "highlight", "page_index": 0, "x": 100.0, "y": 100.0}),
        );

        assert_eq!(response["event"], "error");
        assert!(
            response["message"]
                .as_str()
                .unwrap()
                .contains("unavailable")
        );
        assert_eq!(app.mode(), Mode::Search);
        assert!(app.external_indicator_bounds().is_none());
    }
}
