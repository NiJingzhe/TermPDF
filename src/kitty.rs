use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::{Compression, write::ZlibEncoder};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{self, IsTerminal, Read, Write};
use std::time::{Duration, Instant};

use crate::render::{PageBitmapKey, PageOverlayFrame, RenderedPage};

const ESCAPE_PREFIX: &str = "\x1b_G";
const ESCAPE_SUFFIX: &str = "\x1b\\";
const BASE64_CHUNK_SIZE: usize = 4096;
const BASE_IMAGE_Z_INDEX: i32 = -1_000_000_000;
const OVERLAY_IMAGE_Z_INDEX: i32 = -500_000_000;
const TERMINAL_IMAGE_CACHE_CAPACITY: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyImageIds {
    pub image_id: u32,
    pub placement_id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KittyTransport {
    Direct,
    TmuxPassthrough { pane_left: u16, pane_top: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KittyProbeResult {
    Supported,
    Unsupported,
    Unknown,
}

impl KittyImageIds {
    pub const DEFAULT: Self = Self {
        image_id: 1,
        placement_id: 1,
    };
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn encode_transmit_and_display(rendered: &RenderedPage, ids: KittyImageIds) -> Vec<String> {
    let payload = encode_rgba_payload(&rendered.rgba);
    let chunks = payload
        .as_bytes()
        .chunks(BASE64_CHUNK_SIZE)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
        .collect::<Vec<_>>();

    chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            let has_more = usize::from(index + 1 < chunks.len());
            if index == 0 {
                format!(
                    "{ESCAPE_PREFIX}a=T,q=2,i={},p={},f=32,s={},v={},o=z,C=1,c={},r={},z=-1,m={};{}{ESCAPE_SUFFIX}",
                    ids.image_id,
                    ids.placement_id,
                    rendered.bitmap_width,
                    rendered.bitmap_height,
                    rendered.placement_columns,
                    rendered.placement_rows,
                    has_more,
                    chunk,
                )
            } else {
                format!(
                    "{ESCAPE_PREFIX}m={},q=2;{}{ESCAPE_SUFFIX}",
                    has_more, chunk,
                )
            }
        })
        .collect()
}

pub fn encode_delete_image(ids: KittyImageIds) -> String {
    let _ = ids.placement_id;
    format!(
        "{ESCAPE_PREFIX}a=d,d=I,q=2,i={}{}",
        ids.image_id, ESCAPE_SUFFIX
    )
}

pub fn encode_probe_query(query_id: u32) -> String {
    format!("{ESCAPE_PREFIX}a=q,t=d,s=1,v=1,i={query_id};AAAA{ESCAPE_SUFFIX}")
}

pub fn parse_probe_response(response: &str, query_id: u32) -> KittyProbeResult {
    let expected_prefix = format!("\x1b_Gi={query_id};");
    if response.contains(&expected_prefix) {
        KittyProbeResult::Supported
    } else if response.contains("\x1b[") {
        KittyProbeResult::Unsupported
    } else {
        KittyProbeResult::Unknown
    }
}

/// Probe the terminal for Kitty graphics support at runtime.
///
/// Sends a Kitty graphics query (`a=q`) and reads the response.
/// Returns `Some(true)` if the terminal responds with a valid Kitty response,
/// `Some(false)` if it responds with a CSI sequence (indicating it doesn't understand
/// Kitty but does understand escape sequences), or `None` if there's no response
/// (timeout) or stdin is not a terminal.
///
/// The caller should fall back to environment variable detection when this returns `None`.
pub fn probe_kitty_graphics(timeout: Duration) -> Option<bool> {
    if !std::io::stdin().is_terminal() {
        return None;
    }

    let guard = ProbeRawModeGuard::enable()?;
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();

    let query_id = 0xDEAD_BEEF;
    let query = encode_probe_query(query_id);
    let transport = crate::platform::kitty_transport();
    let wrapped = wrap_command_for_transport(&query, transport);

    let result = ask_probe(&mut writer, wrapped.as_bytes(), timeout, query_id);

    drop(guard);
    result
}

fn ask_probe(
    writer: &mut impl Write,
    query: &[u8],
    timeout: Duration,
    query_id: u32,
) -> Option<bool> {
    writer.write_all(query).ok()?;
    writer.flush().ok()?;
    let reply = read_probe_reply(timeout)?;
    match parse_probe_response(&reply, query_id) {
        KittyProbeResult::Supported => Some(true),
        KittyProbeResult::Unsupported => Some(false),
        KittyProbeResult::Unknown => None,
    }
}

fn read_probe_reply(timeout: Duration) -> Option<String> {
    let mut stdin = std::io::stdin();
    let mut reply = String::new();
    let mut buffer = [0u8; 128];
    let deadline = Instant::now() + timeout;

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if !probe_input_is_ready(remaining) {
            break;
        }
        match stdin.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => reply.push_str(&String::from_utf8_lossy(&buffer[..read])),
        }
        // Kitty responses end with ST (ESC \), while cell-size responses are
        // a complete CSI sequence ending in 't'. A bare 't' inside an error
        // message must not terminate the read and leave the rest as input.
        if probe_reply_is_complete(&reply) {
            break;
        }
    }

    (!reply.is_empty()).then_some(reply)
}

fn probe_reply_is_complete(reply: &str) -> bool {
    reply.contains(ESCAPE_SUFFIX) || (reply.contains("\x1b[") && reply.ends_with('t'))
}

fn probe_input_is_ready(timeout: Duration) -> bool {
    let mut descriptor = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let milliseconds = timeout.as_millis().min(i32::MAX as u128) as i32;

    // SAFETY: `descriptor` points at a single initialized pollfd that stays alive
    // for the whole call, and the count matches the pointer.
    unsafe { libc::poll(&mut descriptor, 1, milliseconds) > 0 }
}

struct ProbeRawModeGuard;

impl ProbeRawModeGuard {
    fn enable() -> Option<Self> {
        crossterm::terminal::enable_raw_mode().ok().map(|()| Self)
    }
}

impl Drop for ProbeRawModeGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

pub fn wrap_command_for_transport(command: &str, transport: KittyTransport) -> String {
    match transport {
        KittyTransport::Direct => command.to_string(),
        KittyTransport::TmuxPassthrough {
            pane_left,
            pane_top,
        } => wrap_command_for_tmux(command, pane_left, pane_top),
    }
}

fn wrap_command_for_tmux(command: &str, pane_left: u16, pane_top: u16) -> String {
    if let Some((row, col, remaining)) = split_leading_cursor_position(command)
        && remaining.starts_with(ESCAPE_PREFIX)
    {
        let row = row.saturating_add(pane_top);
        let col = col.saturating_add(pane_left);
        let command = format!("\x1b7\x1b[{row};{col}H{remaining}\x1b8");
        return wrap_tmux_passthrough(&command);
    }

    wrap_kitty_sequences_for_tmux(command)
}

fn split_leading_cursor_position(command: &str) -> Option<(u16, u16, &str)> {
    let rest = command.strip_prefix("\x1b[")?;
    let terminator = rest.find('H')?;
    let (row, col) = rest[..terminator].split_once(';')?;
    let row = row.parse().ok()?;
    let col = col.parse().ok()?;

    Some((row, col, &rest[terminator + 1..]))
}

fn wrap_kitty_sequences_for_tmux(command: &str) -> String {
    let mut wrapped = String::with_capacity(command.len());
    let mut remaining = command;

    while let Some(start) = remaining.find(ESCAPE_PREFIX) {
        wrapped.push_str(&remaining[..start]);

        let sequence_start = &remaining[start..];
        let Some(end) = sequence_start.find(ESCAPE_SUFFIX) else {
            wrapped.push_str(sequence_start);
            return wrapped;
        };

        let sequence_end = end + ESCAPE_SUFFIX.len();
        wrapped.push_str(&wrap_tmux_passthrough(&sequence_start[..sequence_end]));
        remaining = &sequence_start[sequence_end..];
    }

    wrapped.push_str(remaining);
    wrapped
}

fn wrap_tmux_passthrough(command: &str) -> String {
    let escaped = command.replace('\x1b', "\x1b\x1b");
    format!("\x1bPtmux;{escaped}\x1b\\")
}

pub fn encode_transmit_only(rendered: &RenderedPage, image_id: u32) -> Vec<String> {
    let payload = encode_rgba_payload(&rendered.rgba);
    let chunks = payload
        .as_bytes()
        .chunks(BASE64_CHUNK_SIZE)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
        .collect::<Vec<_>>();

    chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            let has_more = usize::from(index + 1 < chunks.len());
            if index == 0 {
                format!(
                    "{ESCAPE_PREFIX}a=t,q=2,i={},f=32,s={},v={},o=z,m={};{}{ESCAPE_SUFFIX}",
                    image_id, rendered.bitmap_width, rendered.bitmap_height, has_more, chunk,
                )
            } else {
                format!("{ESCAPE_PREFIX}m={},q=2;{}{ESCAPE_SUFFIX}", has_more, chunk,)
            }
        })
        .collect()
}

pub fn encode_put_existing_image(
    rendered: &RenderedPage,
    ids: KittyImageIds,
    z_index: i32,
) -> String {
    format!(
        "{ESCAPE_PREFIX}a=p,q=2,i={},p={},c={},r={},C=1,z={}{ESCAPE_SUFFIX}",
        ids.image_id,
        ids.placement_id,
        rendered.placement_columns,
        rendered.placement_rows,
        z_index,
    )
}

pub fn encode_positioned_put_existing_image(
    rendered: &RenderedPage,
    ids: KittyImageIds,
    z_index: i32,
) -> String {
    format!(
        "\x1b[{};{}H{}",
        rendered.placement_row + 1,
        rendered.placement_col + 1,
        encode_put_existing_image(rendered, ids, z_index)
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BitmapKey {
    pub page_index: usize,
    pub placement_col: u16,
    pub placement_row: u16,
    pub placement_columns: u16,
    pub placement_rows: u16,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub rgba_hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacementState {
    pub image_id: u32,
    pub placement_id: u32,
}

#[derive(Clone, Debug)]
pub struct RendererState {
    next_image_id: u32,
    placements: HashMap<usize, PlacementState>,
    last_bitmaps: HashMap<usize, BitmapKey>,
    allocated_image_ids: HashSet<u32>,
    pending_delete_image_ids: HashSet<u32>,
    next_z: i32,
}

#[derive(Clone, Debug)]
pub struct HighlightRendererState {
    next_image_id: u32,
    placements: HashMap<usize, PlacementState>,
    last_bitmaps: HashMap<usize, BitmapKey>,
    next_z: i32,
}

impl Default for HighlightRendererState {
    fn default() -> Self {
        Self {
            next_image_id: 10_000,
            placements: HashMap::new(),
            last_bitmaps: HashMap::new(),
            next_z: -1_000_000_000,
        }
    }
}

impl Default for RendererState {
    fn default() -> Self {
        Self {
            next_image_id: 1,
            placements: HashMap::new(),
            last_bitmaps: HashMap::new(),
            allocated_image_ids: HashSet::new(),
            pending_delete_image_ids: HashSet::new(),
            next_z: -1_000_000_000,
        }
    }
}

impl RendererState {
    pub fn prepare_commands(&mut self, rendered_pages: &[RenderedPage]) -> Vec<String> {
        let mut commands = Vec::new();
        let visible_pages = rendered_pages
            .iter()
            .map(|rendered| rendered.page_index)
            .collect::<Vec<_>>();

        let stale_pages = self
            .placements
            .keys()
            .copied()
            .filter(|page_index| !visible_pages.contains(page_index))
            .collect::<Vec<_>>();

        for page_index in stale_pages {
            if let Some(placement) = self.placements.remove(&page_index) {
                self.pending_delete_image_ids.insert(placement.image_id);
                commands.push(encode_delete_image(KittyImageIds {
                    image_id: placement.image_id,
                    placement_id: placement.placement_id,
                }));
            }
            self.last_bitmaps.remove(&page_index);
        }

        for rendered in rendered_pages {
            commands.extend(self.prepare_page_commands(rendered));
        }

        commands
    }

    fn prepare_page_commands(&mut self, rendered: &RenderedPage) -> Vec<String> {
        let bitmap_key = BitmapKey {
            page_index: rendered.page_index,
            placement_col: rendered.placement_col,
            placement_row: rendered.placement_row,
            placement_columns: rendered.placement_columns,
            placement_rows: rendered.placement_rows,
            bitmap_width: rendered.bitmap_width,
            bitmap_height: rendered.bitmap_height,
            rgba_hash: rgba_hash(&rendered.rgba),
        };
        let mut commands = Vec::new();
        let last_bitmap = self.last_bitmaps.get(&rendered.page_index).copied();

        if last_bitmap != Some(bitmap_key) {
            let placement = self
                .placements
                .entry(rendered.page_index)
                .or_insert_with(|| PlacementState {
                    image_id: 0,
                    placement_id: rendered.page_index as u32 + 1,
                });
            let previous_image_id = placement.image_id;
            let image_id = self.next_image_id;
            self.next_image_id += 1;
            self.allocated_image_ids.insert(image_id);
            placement.image_id = image_id;
            commands.extend(encode_transmit_only(rendered, image_id));
            commands.push(encode_positioned_put_existing_image(
                rendered,
                KittyImageIds {
                    image_id: placement.image_id,
                    placement_id: placement.placement_id,
                },
                self.next_z,
            ));
            self.next_z = self.next_z.saturating_add(1);
            if previous_image_id != 0 {
                self.pending_delete_image_ids.insert(previous_image_id);
                commands.push(encode_delete_image(KittyImageIds {
                    image_id: previous_image_id,
                    placement_id: placement.placement_id,
                }));
            }
            self.last_bitmaps.insert(rendered.page_index, bitmap_key);
        }

        commands
    }

    pub fn confirm_commands_written(&mut self) {
        for image_id in self.pending_delete_image_ids.drain() {
            self.allocated_image_ids.remove(&image_id);
        }
    }

    pub fn clear_commands(&mut self) -> Vec<String> {
        let commands = self
            .allocated_image_ids
            .drain()
            .map(|image_id| {
                encode_delete_image(KittyImageIds {
                    image_id,
                    placement_id: 0,
                })
            })
            .collect::<Vec<_>>();
        self.placements.clear();
        self.last_bitmaps.clear();
        self.pending_delete_image_ids.clear();
        commands
    }
}

impl HighlightRendererState {
    pub fn prepare_commands(&mut self, rendered: &RenderedPage) -> Vec<String> {
        let bitmap_key = BitmapKey {
            page_index: rendered.page_index,
            placement_col: rendered.placement_col,
            placement_row: rendered.placement_row,
            placement_columns: rendered.placement_columns,
            placement_rows: rendered.placement_rows,
            bitmap_width: rendered.bitmap_width,
            bitmap_height: rendered.bitmap_height,
            rgba_hash: rgba_hash(&rendered.rgba),
        };
        let mut commands = Vec::new();
        let last_bitmap = self.last_bitmaps.get(&rendered.page_index).copied();

        if last_bitmap != Some(bitmap_key) {
            let placement = self
                .placements
                .entry(rendered.page_index)
                .or_insert_with(|| PlacementState {
                    image_id: 0,
                    placement_id: rendered.page_index as u32 + 10_001,
                });
            let previous_image_id = placement.image_id;
            let image_id = self.next_image_id;
            self.next_image_id += 1;
            placement.image_id = image_id;
            commands.extend(encode_transmit_only(rendered, image_id));
            commands.push(encode_positioned_put_existing_image(
                rendered,
                KittyImageIds {
                    image_id: placement.image_id,
                    placement_id: placement.placement_id,
                },
                self.next_z,
            ));
            self.next_z = self.next_z.saturating_add(1);
            if previous_image_id != 0 {
                commands.push(encode_delete_image(KittyImageIds {
                    image_id: previous_image_id,
                    placement_id: placement.placement_id,
                }));
            }
            self.last_bitmaps.insert(rendered.page_index, bitmap_key);
        }

        commands
    }
}

fn encode_rgba_payload(rgba: &[u8]) -> String {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(rgba)
        .expect("writing RGBA bytes into zlib encoder should succeed");
    let compressed = encoder
        .finish()
        .expect("finishing zlib encoder should succeed");
    STANDARD.encode(compressed)
}

fn rgba_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, Copy, Debug)]
pub struct KittyPageCrop<'a> {
    pub key: PageBitmapKey,
    pub rgba: &'a [u8],
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub placement_col: u16,
    pub placement_row: u16,
    pub frame_offset_x: u16,
    pub frame_offset_y: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CropPlacementKey {
    image_id: u32,
    placement_col: u16,
    placement_row: u16,
    crop_x: u32,
    crop_y: u32,
    crop_width: u32,
    crop_height: u32,
    frame_offset_x: u16,
    frame_offset_y: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverlayPlacementKey {
    placement_col: u16,
    placement_row: u16,
    offset_x: u16,
    offset_y: u16,
    width: u32,
    height: u32,
    rgba_hash: u64,
}

#[derive(Clone, Debug)]
pub struct LayeredRendererState {
    next_image_id: u32,
    transmitted_pages: HashMap<PageBitmapKey, u32>,
    transmitted_order: VecDeque<PageBitmapKey>,
    active_page_placements: HashMap<usize, CropPlacementKey>,
    active_overlays: HashMap<usize, (u32, OverlayPlacementKey)>,
    allocated_image_ids: HashSet<u32>,
    pending_delete_image_ids: HashSet<u32>,
    deferred_delete_image_ids: HashSet<u32>,
    rgb_scratch: Vec<u8>,
    zlib_scratch: Vec<u8>,
    b64_scratch: String,
    cmd_scratch: Vec<u8>,
}

impl Default for LayeredRendererState {
    fn default() -> Self {
        Self {
            next_image_id: 1,
            transmitted_pages: HashMap::new(),
            transmitted_order: VecDeque::new(),
            active_page_placements: HashMap::new(),
            active_overlays: HashMap::new(),
            allocated_image_ids: HashSet::new(),
            pending_delete_image_ids: HashSet::new(),
            deferred_delete_image_ids: HashSet::new(),
            rgb_scratch: Vec::new(),
            zlib_scratch: Vec::new(),
            b64_scratch: String::new(),
            cmd_scratch: Vec::new(),
        }
    }
}

impl LayeredRendererState {
    pub fn write_frame(
        &mut self,
        pages: &[KittyPageCrop<'_>],
        overlays: &[PageOverlayFrame],
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        // 1. Hide placements for pages no longer visible while keeping their bitmaps cached.
        let stale_pages = self
            .active_page_placements
            .keys()
            .copied()
            .filter(|page_index| !pages.iter().any(|page| page.key.page_index == *page_index))
            .collect::<Vec<_>>();
        for page_index in stale_pages {
            if let Some(prev) = self.active_page_placements.remove(&page_index) {
                self.write_delete_placement(
                    prev.image_id,
                    page_index as u32 + 1,
                    transport,
                    writer,
                )?;
            }
        }

        // 2. Transmit any newly visible page bitmaps once (as RGB f=24, zlib compressed).
        let mut page_image_ids = Vec::with_capacity(pages.len());
        for page in pages {
            let image_id = if let Some(&existing_id) = self.transmitted_pages.get(&page.key) {
                self.touch_transmitted_page(page.key);
                existing_id
            } else {
                let image_id = self.allocate_image_id();
                self.write_transmit_rgb_from_rgba(
                    image_id,
                    page.key.bitmap_width,
                    page.key.bitmap_height,
                    page.rgba,
                    transport,
                    writer,
                )?;
                self.transmitted_pages.insert(page.key, image_id);
                self.touch_transmitted_page(page.key);
                image_id
            };
            page_image_ids.push(image_id);
        }

        // 3. Evict LRU transmitted bitmaps from terminal RAM when over capacity (never evict visible ones).
        while self.transmitted_pages.len() > TERMINAL_IMAGE_CACHE_CAPACITY {
            let Some(pos) = self
                .transmitted_order
                .iter()
                .position(|key| !pages.iter().any(|page| page.key == *key))
            else {
                break;
            };
            let evicted_key = self
                .transmitted_order
                .remove(pos)
                .expect("eviction position exists");
            if let Some(evicted_id) = self.transmitted_pages.remove(&evicted_key) {
                self.pending_delete_image_ids.insert(evicted_id);
                self.write_delete_image(evicted_id, transport, writer)?;
            }
        }

        // 4. Emit lightweight a=p crop placements for pages whose visible crop/position changed.
        for (page, image_id) in pages.iter().zip(page_image_ids) {
            if page.crop_width == 0 || page.crop_height == 0 {
                continue;
            }
            let page_index = page.key.page_index;
            let placement_id = page_index as u32 + 1;
            let desired = CropPlacementKey {
                image_id,
                placement_col: page.placement_col,
                placement_row: page.placement_row,
                crop_x: page.crop_x,
                crop_y: page.crop_y,
                crop_width: page.crop_width,
                crop_height: page.crop_height,
                frame_offset_x: page.frame_offset_x,
                frame_offset_y: page.frame_offset_y,
            };

            let prev = self.active_page_placements.get(&page_index).copied();
            if prev == Some(desired) {
                continue;
            }
            if let Some(prev_placement) = prev
                && prev_placement.image_id != image_id
                && !self
                    .pending_delete_image_ids
                    .contains(&prev_placement.image_id)
            {
                self.write_delete_placement(
                    prev_placement.image_id,
                    placement_id,
                    transport,
                    writer,
                )?;
            }

            self.write_put_crop(
                image_id,
                placement_id,
                desired,
                BASE_IMAGE_Z_INDEX,
                transport,
                writer,
            )?;
            self.active_page_placements.insert(page_index, desired);
        }

        // 5. Update tight-bbox RGBA overlays (cursor, selection, search highlights, follow tags).
        let stale_overlays = self
            .active_overlays
            .keys()
            .copied()
            .filter(|page_index| !overlays.iter().any(|ov| ov.page_index == *page_index))
            .collect::<Vec<_>>();
        for page_index in stale_overlays {
            if let Some((old_id, _)) = self.active_overlays.remove(&page_index) {
                self.pending_delete_image_ids.insert(old_id);
                self.write_delete_image(old_id, transport, writer)?;
            }
        }

        for overlay in overlays {
            if overlay.width == 0 || overlay.height == 0 {
                continue;
            }
            let desired = OverlayPlacementKey {
                placement_col: overlay.placement_col,
                placement_row: overlay.placement_row,
                offset_x: overlay.offset_x,
                offset_y: overlay.offset_y,
                width: overlay.width,
                height: overlay.height,
                rgba_hash: rgba_hash(&overlay.rgba),
            };
            if let Some((_, current)) = self.active_overlays.get(&overlay.page_index)
                && *current == desired
            {
                continue;
            }

            let overlay_id = self.allocate_image_id();
            let placement_id = overlay.page_index as u32 + 10_001;
            self.write_transmit_rgba(
                overlay_id,
                overlay.width,
                overlay.height,
                &overlay.rgba,
                transport,
                writer,
            )?;
            self.write_put_overlay(
                overlay_id,
                placement_id,
                overlay.placement_col,
                overlay.placement_row,
                overlay.offset_x,
                overlay.offset_y,
                OVERLAY_IMAGE_Z_INDEX,
                transport,
                writer,
            )?;

            if let Some((prev_id, _)) = self
                .active_overlays
                .insert(overlay.page_index, (overlay_id, desired))
            {
                self.pending_delete_image_ids.insert(prev_id);
                self.write_delete_image(prev_id, transport, writer)?;
            }
        }

        let deferred = self.deferred_delete_image_ids.drain().collect::<Vec<_>>();
        for image_id in deferred {
            self.write_delete_image(image_id, transport, writer)?;
            self.allocated_image_ids.remove(&image_id);
        }

        Ok(())
    }

    pub fn hide_placements(
        &mut self,
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        let active_pages = self.active_page_placements.drain().collect::<Vec<_>>();
        for (page_index, placement) in active_pages {
            self.write_delete_placement(
                placement.image_id,
                page_index as u32 + 1,
                transport,
                writer,
            )?;
        }
        let active_overlays = self.active_overlays.drain().collect::<Vec<_>>();
        for (_, (overlay_id, _)) in active_overlays {
            self.pending_delete_image_ids.insert(overlay_id);
            self.write_delete_image(overlay_id, transport, writer)?;
        }
        Ok(())
    }

    pub fn confirm_commands_written(&mut self) {
        for image_id in self.pending_delete_image_ids.drain() {
            self.allocated_image_ids.remove(&image_id);
        }
    }

    /// Forget terminal-side page and overlay images for the current document
    /// while keeping them visible until the next frame has uploaded and placed
    /// their replacements.
    pub fn invalidate_document(&mut self) {
        for image_id in self.transmitted_pages.drain().map(|(_, image_id)| image_id) {
            self.deferred_delete_image_ids.insert(image_id);
        }
        for (overlay_id, _) in self.active_overlays.drain().map(|(_, entry)| entry) {
            self.deferred_delete_image_ids.insert(overlay_id);
        }
        self.transmitted_order.clear();
        self.active_page_placements.clear();
    }

    pub fn clear_all(
        &mut self,
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        let ids = self.allocated_image_ids.drain().collect::<Vec<_>>();
        for image_id in ids {
            self.write_delete_image(image_id, transport, writer)?;
        }
        self.transmitted_pages.clear();
        self.transmitted_order.clear();
        self.active_page_placements.clear();
        self.active_overlays.clear();
        self.pending_delete_image_ids.clear();
        self.deferred_delete_image_ids.clear();
        Ok(())
    }

    fn allocate_image_id(&mut self) -> u32 {
        let image_id = self.next_image_id;
        self.next_image_id += 1;
        self.allocated_image_ids.insert(image_id);
        image_id
    }

    fn touch_transmitted_page(&mut self, key: PageBitmapKey) {
        if self.transmitted_order.back() == Some(&key) {
            return;
        }
        if let Some(pos) = self.transmitted_order.iter().position(|k| k == &key) {
            self.transmitted_order.remove(pos);
        }
        self.transmitted_order.push_back(key);
    }

    fn write_transmit_rgb_from_rgba(
        &mut self,
        image_id: u32,
        width: u32,
        height: u32,
        rgba: &[u8],
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        self.rgb_scratch.clear();
        self.rgb_scratch.reserve((rgba.len() / 4) * 3);
        for px in rgba.chunks_exact(4) {
            self.rgb_scratch.extend_from_slice(&px[..3]);
        }

        self.zlib_scratch.clear();
        let mut encoder =
            ZlibEncoder::new(std::mem::take(&mut self.zlib_scratch), Compression::fast());
        encoder.write_all(&self.rgb_scratch)?;
        self.zlib_scratch = encoder.finish()?;

        self.b64_scratch.clear();
        STANDARD.encode_string(&self.zlib_scratch, &mut self.b64_scratch);

        write_chunked_transmit(
            &mut self.cmd_scratch,
            image_id,
            24,
            width,
            height,
            self.b64_scratch.as_bytes(),
            transport,
            writer,
        )
    }

    fn write_transmit_rgba(
        &mut self,
        image_id: u32,
        width: u32,
        height: u32,
        rgba: &[u8],
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        self.zlib_scratch.clear();
        let mut encoder =
            ZlibEncoder::new(std::mem::take(&mut self.zlib_scratch), Compression::fast());
        encoder.write_all(rgba)?;
        self.zlib_scratch = encoder.finish()?;

        self.b64_scratch.clear();
        STANDARD.encode_string(&self.zlib_scratch, &mut self.b64_scratch);

        write_chunked_transmit(
            &mut self.cmd_scratch,
            image_id,
            32,
            width,
            height,
            self.b64_scratch.as_bytes(),
            transport,
            writer,
        )
    }

    fn write_put_crop(
        &mut self,
        image_id: u32,
        placement_id: u32,
        crop: CropPlacementKey,
        z_index: i32,
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        self.cmd_scratch.clear();
        write!(
            &mut self.cmd_scratch,
            "a=p,q=2,i={image_id},p={placement_id},x={},y={},w={},h={},X={},Y={},C=1,z={z_index}",
            crop.crop_x,
            crop.crop_y,
            crop.crop_width,
            crop.crop_height,
            crop.frame_offset_x,
            crop.frame_offset_y,
        )?;
        write_wrapped_kitty_sequence(
            writer,
            transport,
            Some((crop.placement_row + 1, crop.placement_col + 1)),
            &self.cmd_scratch,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn write_put_overlay(
        &mut self,
        image_id: u32,
        placement_id: u32,
        placement_col: u16,
        placement_row: u16,
        offset_x: u16,
        offset_y: u16,
        z_index: i32,
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        self.cmd_scratch.clear();
        write!(
            &mut self.cmd_scratch,
            "a=p,q=2,i={image_id},p={placement_id},X={offset_x},Y={offset_y},C=1,z={z_index}"
        )?;
        write_wrapped_kitty_sequence(
            writer,
            transport,
            Some((placement_row + 1, placement_col + 1)),
            &self.cmd_scratch,
        )
    }

    fn write_delete_placement(
        &mut self,
        image_id: u32,
        placement_id: u32,
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        self.cmd_scratch.clear();
        write!(
            &mut self.cmd_scratch,
            "a=d,d=i,q=2,i={image_id},p={placement_id}"
        )?;
        write_wrapped_kitty_sequence(writer, transport, None, &self.cmd_scratch)
    }

    fn write_delete_image(
        &mut self,
        image_id: u32,
        transport: KittyTransport,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        self.cmd_scratch.clear();
        write!(&mut self.cmd_scratch, "a=d,d=I,q=2,i={image_id}")?;
        write_wrapped_kitty_sequence(writer, transport, None, &self.cmd_scratch)
    }
}

#[allow(clippy::too_many_arguments)]
fn write_chunked_transmit(
    cmd_scratch: &mut Vec<u8>,
    image_id: u32,
    format: u8,
    width: u32,
    height: u32,
    b64_payload: &[u8],
    transport: KittyTransport,
    writer: &mut impl Write,
) -> io::Result<()> {
    let chunks: Vec<&[u8]> = if b64_payload.is_empty() {
        vec![&[]]
    } else {
        b64_payload.chunks(BASE64_CHUNK_SIZE).collect()
    };
    let last_idx = chunks.len() - 1;

    for (index, chunk) in chunks.into_iter().enumerate() {
        let has_more = usize::from(index < last_idx);
        cmd_scratch.clear();
        if index == 0 {
            write!(
                cmd_scratch,
                "a=t,q=2,i={image_id},f={format},s={width},v={height},o=z,m={has_more};"
            )?;
        } else {
            write!(cmd_scratch, "m={has_more},q=2;")?;
        }
        cmd_scratch.extend_from_slice(chunk);
        write_wrapped_kitty_sequence(writer, transport, None, cmd_scratch)?;
    }

    Ok(())
}

pub fn write_wrapped_kitty_sequence(
    writer: &mut impl Write,
    transport: KittyTransport,
    cursor_pos_1_based: Option<(u16, u16)>,
    body: &[u8],
) -> io::Result<()> {
    match transport {
        KittyTransport::Direct => {
            if let Some((row, col)) = cursor_pos_1_based {
                write!(writer, "\x1b[{row};{col}H")?;
            }
            writer.write_all(ESCAPE_PREFIX.as_bytes())?;
            writer.write_all(body)?;
            writer.write_all(ESCAPE_SUFFIX.as_bytes())
        }
        KittyTransport::TmuxPassthrough {
            pane_left,
            pane_top,
        } => {
            if let Some((row, col)) = cursor_pos_1_based {
                let row = row.saturating_add(pane_top);
                let col = col.saturating_add(pane_left);
                write!(writer, "\x1bPtmux;\x1b\x1b7\x1b\x1b[{row};{col}H\x1b\x1b_G")?;
                writer.write_all(body)?;
                writer.write_all(b"\x1b\x1b\\\x1b\x1b8\x1b\\")
            } else {
                writer.write_all(b"\x1bPtmux;\x1b\x1b_G")?;
                writer.write_all(body)?;
                writer.write_all(b"\x1b\x1b\\\x1b\\")
            }
        }
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    #[test]
    fn incomplete_graphics_error_text_does_not_end_the_probe() {
        assert!(!probe_reply_is_complete("insufficient image data"));
        assert!(probe_reply_is_complete("\x1b[6;20;10t"));
        assert!(probe_reply_is_complete("\x1b_Gi=1;OK\x1b\\"));
    }
}
