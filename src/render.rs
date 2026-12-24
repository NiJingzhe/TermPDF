use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crossterm::terminal::WindowSize;
use ratatui::layout::Rect;

use crate::document::{Document, PdfRect};

const FALLBACK_CELL_WIDTH_PX: u16 = 8;
const FALLBACK_CELL_HEIGHT_PX: u16 = 16;
const DEFAULT_RENDER_CACHE_CAPACITY: usize = 32;
pub const PAGE_GAP_PX: u32 = 24;
pub const PAGE_PRELOAD_RADIUS: usize = 5;
pub const SEARCH_HIGHLIGHT_RGBA: [u8; 4] = [255, 235, 59, 96];
pub const ACTIVE_SEARCH_HIGHLIGHT_RGBA: [u8; 4] = [255, 193, 7, 160];
pub const SELECTION_HIGHLIGHT_RGBA: [u8; 4] = [3, 169, 244, 120];
pub const CURSOR_HIGHLIGHT_RGBA: [u8; 4] = SELECTION_HIGHLIGHT_RGBA;
pub const DESTINATION_INDICATOR_RGB: [u8; 3] = [
    SELECTION_HIGHLIGHT_RGBA[0],
    SELECTION_HIGHLIGHT_RGBA[1],
    SELECTION_HIGHLIGHT_RGBA[2],
];
pub const FOLLOW_TAG_BG_RGBA: [u8; 4] = [255, 235, 59, 255];
pub const FOLLOW_TAG_FG_RGBA: [u8; 4] = [0, 0, 0, 255];
const FOLLOW_TAG_FONT_SCALE: u32 = 2;
const FOLLOW_TAG_GLYPH_WIDTH: u32 = 5;
const FOLLOW_TAG_GLYPH_HEIGHT: u32 = 7;
const FOLLOW_TAG_GLYPH_SPACING: u32 = 1;
const FOLLOW_TAG_PADDING_X: u32 = 4;
const FOLLOW_TAG_PADDING_Y: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellPixels {
    pub width: u16,
    pub height: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewportPixels {
    pub area: Rect,
    pub cell: CellPixels,
    pub cell_pixels_known: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewportOffset {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DestinationIndicator {
    pub bounds: PdfRect,
    pub opacity: f32,
    pub color: [u8; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentLayoutPage {
    pub page_index: usize,
    pub doc_y: u32,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentLayout {
    pub pages: Vec<DocumentLayoutPage>,
    pub total_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisiblePagePlan {
    pub page_index: usize,
    pub area: Rect,
    pub placement_col: u16,
    pub placement_row: u16,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub placement_columns: u16,
    pub placement_rows: u16,
    pub frame_offset_x: u16,
    pub frame_offset_y: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameOffsets {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FollowTag {
    pub bounds: PdfRect,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRenderPlan {
    pub page_index: usize,
    pub area: Rect,
    pub placement_col: u16,
    pub placement_row: u16,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub placement_columns: u16,
    pub placement_rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageBitmapKey {
    pub page_index: usize,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub dark_mode: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageOverlayFrame {
    pub page_index: usize,
    pub placement_col: u16,
    pub placement_row: u16,
    pub offset_x: u16,
    pub offset_y: u16,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageRenderInfo {
    pub page_index: usize,
    pub placement_col: u16,
    pub placement_row: u16,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub placement_columns: u16,
    pub placement_rows: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedPage {
    pub page_index: usize,
    pub placement_col: u16,
    pub placement_row: u16,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub placement_columns: u16,
    pub placement_rows: u16,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayPlacement {
    pub cell_x: u16,
    pub cell_y: u16,
    pub columns: u16,
    pub rows: u16,
    pub offset_x: u16,
    pub offset_y: u16,
    pub width_px: u16,
    pub height_px: u16,
    pub cell: CellPixels,
}

impl RenderedPage {
    pub fn info(&self) -> PageRenderInfo {
        PageRenderInfo {
            page_index: self.page_index,
            placement_col: self.placement_col,
            placement_row: self.placement_row,
            bitmap_width: self.bitmap_width,
            bitmap_height: self.bitmap_height,
            crop_x: self.crop_x,
            crop_y: self.crop_y,
            crop_width: self.crop_width,
            crop_height: self.crop_height,
            placement_columns: self.placement_columns,
            placement_rows: self.placement_rows,
        }
    }
}

pub fn build_highlight_mask(
    page_index: usize,
    placement: OverlayPlacement,
    rgba: [u8; 4],
) -> Option<RenderedPage> {
    if placement.columns == 0 || placement.rows == 0 {
        return None;
    }

    let bitmap_width = u32::from(placement.columns) * u32::from(placement.cell.width);
    let bitmap_height = u32::from(placement.rows) * u32::from(placement.cell.height);
    let mut bytes = vec![0u8; (bitmap_width * bitmap_height * 4) as usize];

    let start_x = u32::from(placement.offset_x);
    let start_y = u32::from(placement.offset_y);
    let end_x = (start_x + u32::from(placement.width_px)).min(bitmap_width);
    let end_y = (start_y + u32::from(placement.height_px)).min(bitmap_height);

    for y in start_y..end_y {
        for x in start_x..end_x {
            let index = ((y * bitmap_width + x) * 4) as usize;
            bytes[index..index + 4].copy_from_slice(&rgba);
        }
    }

    Some(RenderedPage {
        page_index,
        placement_col: placement.cell_x,
        placement_row: placement.cell_y,
        bitmap_width,
        bitmap_height,
        crop_x: 0,
        crop_y: 0,
        crop_width: bitmap_width,
        crop_height: bitmap_height,
        placement_columns: placement.columns,
        placement_rows: placement.rows,
        rgba: bytes,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn compose_visible_page_frame(
    source: &RenderedPage,
    page_bbox: PdfRect,
    cell: CellPixels,
    dark_mode: bool,
    passive_highlights: &[PdfRect],
    active_highlight: Option<PdfRect>,
    selection_highlights: &[PdfRect],
    cursor_highlight: Option<PdfRect>,
    follow_tags: &[FollowTag],
) -> RenderedPage {
    compose_visible_page_frame_with_offsets(
        source,
        page_bbox,
        cell,
        dark_mode,
        passive_highlights,
        active_highlight,
        selection_highlights,
        cursor_highlight,
        follow_tags,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compose_visible_page_frame_with_offsets(
    source: &RenderedPage,
    page_bbox: PdfRect,
    cell: CellPixels,
    dark_mode: bool,
    passive_highlights: &[PdfRect],
    active_highlight: Option<PdfRect>,
    selection_highlights: &[PdfRect],
    cursor_highlight: Option<PdfRect>,
    follow_tags: &[FollowTag],
    frame_offsets: Option<FrameOffsets>,
) -> RenderedPage {
    compose_visible_page_frame_with_offsets_and_indicator(
        source,
        page_bbox,
        cell,
        dark_mode,
        passive_highlights,
        active_highlight,
        selection_highlights,
        cursor_highlight,
        None,
        follow_tags,
        frame_offsets,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compose_visible_page_frame_with_offsets_and_indicator(
    source: &RenderedPage,
    page_bbox: PdfRect,
    cell: CellPixels,
    dark_mode: bool,
    passive_highlights: &[PdfRect],
    active_highlight: Option<PdfRect>,
    selection_highlights: &[PdfRect],
    cursor_highlight: Option<PdfRect>,
    indicator: Option<DestinationIndicator>,
    follow_tags: &[FollowTag],
    frame_offsets: Option<FrameOffsets>,
) -> RenderedPage {
    let frame_width = u32::from(source.placement_columns.max(1)) * u32::from(cell.width.max(1));
    let frame_height = u32::from(source.placement_rows.max(1)) * u32::from(cell.height.max(1));
    let mut rgba = vec![0u8; (frame_width * frame_height * 4) as usize];

    let copy_width = source
        .crop_width
        .min(source.bitmap_width.saturating_sub(source.crop_x))
        .min(frame_width);
    let copy_height = source
        .crop_height
        .min(source.bitmap_height.saturating_sub(source.crop_y))
        .min(frame_height);
    let default_offsets = FrameOffsets {
        x: frame_width.saturating_sub(copy_width) / 2,
        y: frame_height.saturating_sub(copy_height) / 2,
    };
    let frame_offsets = frame_offsets.unwrap_or(default_offsets);
    let frame_offset_x = frame_offsets.x.min(frame_width.saturating_sub(copy_width));
    let frame_offset_y = frame_offsets
        .y
        .min(frame_height.saturating_sub(copy_height));

    if frame_offset_x == 0
        && frame_offset_y == 0
        && copy_width == frame_width
        && copy_height == frame_height
        && source.crop_x == 0
        && source.bitmap_width == copy_width
    {
        let src_offset = (source.crop_y * source.bitmap_width * 4) as usize;
        let total_bytes = (copy_width * copy_height * 4) as usize;
        rgba[..total_bytes].copy_from_slice(&source.rgba[src_offset..src_offset + total_bytes]);
    } else {
        for y in 0..copy_height {
            let src_offset =
                (((source.crop_y + y) * source.bitmap_width + source.crop_x) * 4) as usize;
            let dst_offset = (((frame_offset_y + y) * frame_width + frame_offset_x) * 4) as usize;
            let row_bytes = (copy_width * 4) as usize;
            rgba[dst_offset..dst_offset + row_bytes]
                .copy_from_slice(&source.rgba[src_offset..src_offset + row_bytes]);
        }
    }

    if dark_mode {
        invert_visible_region_with_offset(
            &mut rgba,
            frame_width,
            copy_width,
            copy_height,
            frame_offset_x,
            frame_offset_y,
        );
    }

    for bounds in passive_highlights {
        blend_pdf_rect_highlight(
            &mut rgba,
            frame_width,
            copy_width,
            copy_height,
            frame_offset_x,
            frame_offset_y,
            source,
            page_bbox,
            *bounds,
            SEARCH_HIGHLIGHT_RGBA,
        );
    }

    if let Some(bounds) = active_highlight {
        blend_pdf_rect_highlight(
            &mut rgba,
            frame_width,
            copy_width,
            copy_height,
            frame_offset_x,
            frame_offset_y,
            source,
            page_bbox,
            bounds,
            ACTIVE_SEARCH_HIGHLIGHT_RGBA,
        );
    }

    for bounds in selection_highlights {
        blend_pdf_rect_highlight(
            &mut rgba,
            frame_width,
            copy_width,
            copy_height,
            frame_offset_x,
            frame_offset_y,
            source,
            page_bbox,
            *bounds,
            SELECTION_HIGHLIGHT_RGBA,
        );
    }

    if let Some(bounds) = cursor_highlight {
        blend_pdf_rect_highlight(
            &mut rgba,
            frame_width,
            copy_width,
            copy_height,
            frame_offset_x,
            frame_offset_y,
            source,
            page_bbox,
            bounds,
            CURSOR_HIGHLIGHT_RGBA,
        );
    }

    if let Some(indicator) = indicator {
        blend_destination_circle(
            &mut rgba,
            frame_width,
            copy_width,
            copy_height,
            frame_offset_x,
            frame_offset_y,
            source,
            page_bbox,
            indicator.bounds,
            indicator.opacity,
            indicator.color,
        );
    }

    for tag in follow_tags {
        blend_follow_tag(
            &mut rgba,
            frame_width,
            copy_width,
            copy_height,
            frame_offset_x,
            frame_offset_y,
            source,
            page_bbox,
            tag,
        );
    }

    RenderedPage {
        page_index: source.page_index,
        placement_col: source.placement_col,
        placement_row: source.placement_row,
        bitmap_width: frame_width,
        bitmap_height: frame_height,
        crop_x: 0,
        crop_y: 0,
        crop_width: frame_width,
        crop_height: frame_height,
        placement_columns: source.placement_columns,
        placement_rows: source.placement_rows,
        rgba,
    }
}

pub fn invert_rgba_in_place(bytes: &mut [u8]) {
    for chunk in bytes.chunks_exact_mut(4) {
        chunk[0] = 255 - chunk[0];
        chunk[1] = 255 - chunk[1];
        chunk[2] = 255 - chunk[2];
    }
}

pub struct PageBitmapCache {
    entries: HashMap<PageBitmapKey, Arc<[u8]>>,
    order: VecDeque<PageBitmapKey>,
    capacity: usize,
}

impl Default for PageBitmapCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_RENDER_CACHE_CAPACITY)
    }
}

impl PageBitmapCache {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    fn touch(&mut self, key: PageBitmapKey) {
        if self.order.back() == Some(&key) {
            return;
        }
        if let Some(pos) = self.order.iter().position(|existing| existing == &key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn contains(&self, key: PageBitmapKey) -> bool {
        self.entries.contains_key(&key)
    }

    pub fn get(&mut self, key: PageBitmapKey) -> Option<Arc<[u8]>> {
        let value = self.entries.get(&key).cloned()?;
        self.touch(key);
        Some(value)
    }

    pub fn peek(&self, key: PageBitmapKey) -> Option<Arc<[u8]>> {
        self.entries.get(&key).cloned()
    }

    pub fn insert(&mut self, key: PageBitmapKey, rgba: Arc<[u8]>) -> Arc<[u8]> {
        self.entries.insert(key, Arc::clone(&rgba));
        self.touch(key);
        self.evict_if_needed();
        rgba
    }

    pub fn get_or_insert_with<E, F>(
        &mut self,
        key: PageBitmapKey,
        render: F,
    ) -> Result<Arc<[u8]>, E>
    where
        F: FnOnce() -> Result<Arc<[u8]>, E>,
    {
        if let Some(existing) = self.get(key) {
            return Ok(existing);
        }

        let rendered = render()?;
        Ok(self.insert(key, rendered))
    }
}

pub struct PageRenderCache {
    entries: HashMap<PageRenderInfo, RenderedPage>,
    order: VecDeque<PageRenderInfo>,
    capacity: usize,
}

impl Default for PageRenderCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity: DEFAULT_RENDER_CACHE_CAPACITY,
        }
    }
}

impl PageRenderCache {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    fn touch(&mut self, key: PageRenderInfo) {
        if self.order.back() == Some(&key) {
            return;
        }
        if let Some(pos) = self.order.iter().position(|existing| existing == &key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }

    #[allow(dead_code)]
    pub fn contains(&self, key: PageRenderInfo) -> bool {
        self.entries.contains_key(&key)
    }

    #[allow(dead_code)]
    pub fn get(&self, key: PageRenderInfo) -> Option<&RenderedPage> {
        self.entries.get(&key)
    }

    #[allow(dead_code)]
    pub fn insert(&mut self, rendered: RenderedPage) -> &RenderedPage {
        let key = rendered.info();
        self.entries.insert(key, rendered);
        self.touch(key);
        self.evict_if_needed();
        self.entries.get(&key).expect("render cache just inserted")
    }

    pub fn get_or_insert_with<E, F>(
        &mut self,
        key: PageRenderInfo,
        render: F,
    ) -> Result<&RenderedPage, E>
    where
        F: FnOnce() -> Result<RenderedPage, E>,
    {
        if self.entries.contains_key(&key) {
            self.touch(key);
            return Ok(self.entries.get(&key).expect("render cache key exists"));
        }

        let rendered = render()?;
        self.entries.insert(key, rendered);
        self.touch(key);
        self.evict_if_needed();

        Ok(self.entries.get(&key).expect("render cache just inserted"))
    }
}

pub fn cell_pixels_known(window: &WindowSize) -> bool {
    (window.columns > 0 && window.rows > 0 && window.width > 0 && window.height > 0)
        || crate::term_pixels::cached_cell_pixels().is_some()
}

pub fn viewport_pixels(area: Rect, window: WindowSize) -> ViewportPixels {
    let cell_pixels_known = cell_pixels_known(&window);
    let cell = estimate_cell_pixels(window);

    ViewportPixels {
        area,
        cell,
        cell_pixels_known,
        width: u32::from(area.width) * u32::from(cell.width),
        height: u32::from(area.height) * u32::from(cell.height),
    }
}

pub fn build_page_render_plan(
    page_index: usize,
    page_bbox: PdfRect,
    viewport: ViewportPixels,
    zoom_factor: f32,
    viewport_offset: ViewportOffset,
) -> Option<PageRenderPlan> {
    if viewport.area.width == 0 || viewport.area.height == 0 {
        return None;
    }

    let (fit_width, fit_height) = fit_page_to_pixels_by_height(page_bbox, viewport.height);
    let zoom = zoom_factor.max(0.1);
    let bitmap_width = (fit_width as f32 * zoom).round().max(1.0) as u32;
    let bitmap_height = (fit_height as f32 * zoom).round().max(1.0) as u32;
    let crop_width = viewport.width;
    let crop_height = viewport.height;

    if bitmap_width == 0 || bitmap_height == 0 {
        return None;
    }

    let placement_columns = viewport.area.width;
    let placement_rows = viewport.area.height;
    let horizontal_padding = viewport.area.width.saturating_sub(placement_columns) / 2;
    let vertical_padding = viewport.area.height.saturating_sub(placement_rows) / 2;

    let max_crop_x = bitmap_width.saturating_sub(crop_width);
    let max_crop_y = bitmap_height.saturating_sub(crop_height);

    Some(PageRenderPlan {
        page_index,
        area: viewport.area,
        placement_col: viewport.area.x + horizontal_padding,
        placement_row: viewport.area.y + vertical_padding,
        bitmap_width,
        bitmap_height,
        crop_x: viewport_offset.x.min(max_crop_x),
        crop_y: viewport_offset.y.min(max_crop_y),
        crop_width,
        crop_height,
        placement_columns,
        placement_rows,
    })
}

pub fn build_document_layout(
    document: &Document,
    viewport: ViewportPixels,
    zoom_factor: f32,
) -> DocumentLayout {
    let mut pages = Vec::with_capacity(document.pages.len());
    let mut doc_y = 0u32;

    for (page_index, page) in document.pages.iter().enumerate() {
        let (bitmap_width, bitmap_height) =
            fit_page_to_pixels_by_height(page.bbox, viewport.height);
        let zoom = zoom_factor.max(0.1);
        let bitmap_width = (bitmap_width as f32 * zoom).round().max(1.0) as u32;
        let bitmap_height = (bitmap_height as f32 * zoom).round().max(1.0) as u32;

        pages.push(DocumentLayoutPage {
            page_index,
            doc_y,
            bitmap_width,
            bitmap_height,
        });

        doc_y = doc_y
            .saturating_add(bitmap_height)
            .saturating_add(PAGE_GAP_PX);
    }

    let total_height = pages
        .last()
        .map(|page| page.doc_y.saturating_add(page.bitmap_height))
        .unwrap_or(0);

    DocumentLayout {
        pages,
        total_height,
    }
}

pub fn current_page_for_scroll(
    layout: &DocumentLayout,
    scroll_y: u32,
    viewport_height: u32,
) -> usize {
    if layout.pages.is_empty() {
        return 0;
    }

    let center_y = scroll_y.saturating_add(viewport_height / 2);
    if layout.pages.len() <= 8 {
        return layout
            .pages
            .iter()
            .min_by_key(|page| distance_to_vertical_range(center_y, page.doc_y, page.bitmap_height))
            .map(|page| page.page_index)
            .unwrap_or(0);
    }

    let idx = layout.pages.partition_point(|page| page.doc_y <= center_y);
    let prev = idx.saturating_sub(1);
    let prev_page = layout.pages[prev];
    let prev_dist = distance_to_vertical_range(center_y, prev_page.doc_y, prev_page.bitmap_height);

    if let Some(curr_page) = layout.pages.get(idx) {
        let curr_dist =
            distance_to_vertical_range(center_y, curr_page.doc_y, curr_page.bitmap_height);
        if curr_dist < prev_dist {
            return curr_page.page_index;
        }
    }

    prev_page.page_index
}

pub fn build_visible_page_plans(
    layout: &DocumentLayout,
    viewport: ViewportPixels,
    viewport_offset: ViewportOffset,
) -> Vec<VisiblePagePlan> {
    if viewport.area.width == 0 || viewport.area.height == 0 {
        return Vec::new();
    }

    let current_page = current_page_for_scroll(layout, viewport_offset.y, viewport.height);
    let current_page = current_page.min(layout.pages.len().saturating_sub(1));
    let preload_start = current_page.saturating_sub(PAGE_PRELOAD_RADIUS);
    let preload_end = current_page
        .saturating_add(PAGE_PRELOAD_RADIUS)
        .min(layout.pages.len().saturating_sub(1));
    let viewport_top = viewport_offset.y;
    let viewport_bottom = viewport_offset.y.saturating_add(viewport.height);

    layout
        .pages
        .iter()
        .filter(|page| {
            let page_bottom = page.doc_y.saturating_add(page.bitmap_height);
            let intersects_viewport = page_bottom > viewport_top && page.doc_y < viewport_bottom;
            let inside_preload_window =
                page.page_index >= preload_start && page.page_index <= preload_end;
            intersects_viewport || inside_preload_window
        })
        .filter_map(|page| build_visible_page_plan(*page, viewport, viewport_offset))
        .collect()
}

fn build_visible_page_plan(
    page: DocumentLayoutPage,
    viewport: ViewportPixels,
    viewport_offset: ViewportOffset,
) -> Option<VisiblePagePlan> {
    if page.bitmap_width == 0 || page.bitmap_height == 0 {
        return None;
    }

    let visible_top = viewport_offset.y.max(page.doc_y);
    let visible_bottom = viewport_offset
        .y
        .saturating_add(viewport.height)
        .min(page.doc_y.saturating_add(page.bitmap_height));

    if visible_top >= visible_bottom {
        return None;
    }

    let (crop_x, crop_width, placement_x_px) = if page.bitmap_width <= viewport.width {
        (
            0,
            page.bitmap_width,
            viewport.width.saturating_sub(page.bitmap_width) / 2,
        )
    } else {
        let crop_x = viewport_offset
            .x
            .min(page.bitmap_width.saturating_sub(viewport.width));
        (crop_x, viewport.width, 0)
    };
    let crop_y = visible_top.saturating_sub(page.doc_y);
    let crop_height = visible_bottom.saturating_sub(visible_top);
    let placement_y_px = visible_top.saturating_sub(viewport_offset.y);
    let frame_offset_x = (placement_x_px % u32::from(viewport.cell.width.max(1))) as u16;
    let frame_offset_y = (placement_y_px % u32::from(viewport.cell.height.max(1))) as u16;
    let placement_col =
        viewport.area.x + (placement_x_px / u32::from(viewport.cell.width.max(1))) as u16;
    let placement_row =
        viewport.area.y + (placement_y_px / u32::from(viewport.cell.height.max(1))) as u16;
    let placement_columns = (u32::from(frame_offset_x) + crop_width)
        .div_ceil(u32::from(viewport.cell.width.max(1))) as u16;
    let placement_rows = (u32::from(frame_offset_y) + crop_height)
        .div_ceil(u32::from(viewport.cell.height.max(1))) as u16;

    Some(VisiblePagePlan {
        page_index: page.page_index,
        area: viewport.area,
        placement_col,
        placement_row,
        bitmap_width: page.bitmap_width,
        bitmap_height: page.bitmap_height,
        crop_x,
        crop_y,
        crop_width,
        crop_height,
        placement_columns: placement_columns.max(1),
        placement_rows: placement_rows.max(1),
        frame_offset_x,
        frame_offset_y,
    })
}

fn distance_to_vertical_range(position: u32, start: u32, extent: u32) -> u32 {
    let end = start.saturating_add(extent);
    if position < start {
        start.saturating_sub(position)
    } else if position >= end {
        position.saturating_sub(end)
    } else {
        0
    }
}

impl PageRenderPlan {
    pub fn info(&self) -> PageRenderInfo {
        PageRenderInfo {
            page_index: self.page_index,
            placement_col: self.placement_col,
            placement_row: self.placement_row,
            bitmap_width: self.bitmap_width,
            bitmap_height: self.bitmap_height,
            crop_x: self.crop_x,
            crop_y: self.crop_y,
            crop_width: self.crop_width,
            crop_height: self.crop_height,
            placement_columns: self.placement_columns,
            placement_rows: self.placement_rows,
        }
    }
}

fn estimate_cell_pixels(window: WindowSize) -> CellPixels {
    if window.columns > 0 && window.rows > 0 && window.width > 0 && window.height > 0 {
        return CellPixels {
            width: (window.width / window.columns).max(1),
            height: (window.height / window.rows).max(1),
        };
    }

    crate::term_pixels::cached_cell_pixels().unwrap_or(CellPixels {
        width: FALLBACK_CELL_WIDTH_PX,
        height: FALLBACK_CELL_HEIGHT_PX,
    })
}

fn fit_page_to_pixels_by_height(page_bbox: PdfRect, target_height: u32) -> (u32, u32) {
    if target_height == 0 {
        return (0, 0);
    }

    let page_width = page_bbox.width.max(1.0);
    let page_height = page_bbox.height.max(1.0);
    let scale = target_height as f32 / page_height;

    let width = (page_width * scale).round().max(1.0) as u32;
    let height = (page_height * scale).round().max(1.0) as u32;

    (width, height)
}

fn invert_visible_region_with_offset(
    bytes: &mut [u8],
    stride_width: u32,
    visible_width: u32,
    visible_height: u32,
    offset_x: u32,
    offset_y: u32,
) {
    for y in 0..visible_height {
        let row_offset = (((offset_y + y) * stride_width + offset_x) * 4) as usize;
        let row_end = row_offset + (visible_width * 4) as usize;
        invert_rgba_in_place(&mut bytes[row_offset..row_end]);
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_pdf_rect_highlight(
    rgba: &mut [u8],
    frame_width: u32,
    visible_width: u32,
    visible_height: u32,
    frame_offset_x: u32,
    frame_offset_y: u32,
    source: &RenderedPage,
    page_bbox: PdfRect,
    bounds: PdfRect,
    color: [u8; 4],
) {
    let Some((left, top, right, bottom)) = project_pdf_rect_to_visible_pixels(
        source,
        page_bbox,
        bounds,
        visible_width,
        visible_height,
    ) else {
        return;
    };

    for y in top..bottom {
        for x in left..right {
            let offset = ((((frame_offset_y + y) * frame_width) + frame_offset_x + x) * 4) as usize;
            blend_rgba_over(&mut rgba[offset..offset + 4], color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_destination_circle(
    rgba: &mut [u8],
    frame_width: u32,
    visible_width: u32,
    visible_height: u32,
    frame_offset_x: u32,
    frame_offset_y: u32,
    source: &RenderedPage,
    page_bbox: PdfRect,
    bounds: PdfRect,
    opacity: f32,
    color: [u8; 3],
) {
    let Some((left, top, right, bottom)) = project_pdf_rect_edges(
        source.bitmap_width,
        source.bitmap_height,
        source.crop_x,
        source.crop_y,
        page_bbox,
        bounds,
        visible_width,
        visible_height,
    ) else {
        return;
    };
    draw_soft_circle(
        rgba,
        frame_width,
        frame_offset_x as i32 + left,
        frame_offset_y as i32 + top,
        frame_offset_x as i32 + right,
        frame_offset_y as i32 + bottom,
        [
            frame_offset_x as i32,
            frame_offset_y as i32,
            frame_offset_x as i32 + visible_width as i32,
            frame_offset_y as i32 + visible_height as i32,
        ],
        opacity,
        color,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_soft_circle(
    rgba: &mut [u8],
    stride_width: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    clip: [i32; 4],
    opacity: f32,
    color: [u8; 3],
) {
    if right <= left || bottom <= top || stride_width == 0 {
        return;
    }
    let stride_height = rgba.len() as u32 / (stride_width * 4);
    let start_x = left.max(clip[0]).max(0) as u32;
    let start_y = top.max(clip[1]).max(0) as u32;
    let end_x = right.min(clip[2]).max(0).min(stride_width as i32) as u32;
    let end_y = bottom.min(clip[3]).max(0).min(stride_height as i32) as u32;
    if start_x >= end_x || start_y >= end_y {
        return;
    }
    let center_x = (left + right) as f32 / 2.0;
    let center_y = (top + bottom) as f32 / 2.0;
    let radius_x = (right - left) as f32 / 2.0;
    let radius_y = (bottom - top) as f32 / 2.0;
    for y in start_y..end_y {
        for x in start_x..end_x {
            let dx = (x as f32 + 0.5 - center_x) / radius_x;
            let dy = (y as f32 + 0.5 - center_y) / radius_y;
            let distance = dx * dx + dy * dy;
            if distance >= 1.0 {
                continue;
            }
            let radius = distance.sqrt();
            let falloff = if radius <= 0.5 {
                1.0
            } else {
                let t = ((radius - 0.5) * 2.0).clamp(0.0, 1.0);
                1.0 - t * t * (3.0 - 2.0 * t)
            };
            let alpha = (opacity.clamp(0.0, 1.0) * 255.0 * falloff).round() as u8;
            if alpha == 0 {
                continue;
            }
            let offset = ((y * stride_width + x) * 4) as usize;
            blend_rgba_over(
                &mut rgba[offset..offset + 4],
                [color[0], color[1], color[2], alpha],
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_follow_tag(
    rgba: &mut [u8],
    frame_width: u32,
    visible_width: u32,
    visible_height: u32,
    frame_offset_x: u32,
    frame_offset_y: u32,
    source: &RenderedPage,
    page_bbox: PdfRect,
    tag: &FollowTag,
) {
    let Some((left, top, _, _)) = project_pdf_rect_to_visible_pixels(
        source,
        page_bbox,
        tag.bounds,
        visible_width,
        visible_height,
    ) else {
        return;
    };

    let (tag_width, tag_height) = follow_tag_badge_size(&tag.label);
    let tag_width = tag_width.min(visible_width.saturating_sub(left));
    let tag_height = tag_height.min(visible_height.saturating_sub(top));
    let glyph_advance = (FOLLOW_TAG_GLYPH_WIDTH + FOLLOW_TAG_GLYPH_SPACING) * FOLLOW_TAG_FONT_SCALE;
    let bg_right = left.saturating_add(tag_width).min(visible_width);
    let bg_bottom = top.saturating_add(tag_height).min(visible_height);

    for y in top..bg_bottom {
        for x in left..bg_right {
            let offset = ((((frame_offset_y + y) * frame_width) + frame_offset_x + x) * 4) as usize;
            blend_rgba_over(&mut rgba[offset..offset + 4], FOLLOW_TAG_BG_RGBA);
        }
    }

    let mut cursor_x = left + FOLLOW_TAG_PADDING_X;
    let baseline_y = top + FOLLOW_TAG_PADDING_Y;
    for ch in tag.label.chars() {
        draw_glyph_5x7_scaled(
            rgba,
            frame_width,
            frame_offset_x,
            frame_offset_y,
            cursor_x,
            baseline_y,
            ch,
            FOLLOW_TAG_FG_RGBA,
            bg_right,
            bg_bottom,
        );
        cursor_x = cursor_x.saturating_add(glyph_advance);
    }
}

pub fn follow_tag_badge_size(label: &str) -> (u32, u32) {
    let glyph_advance = (FOLLOW_TAG_GLYPH_WIDTH + FOLLOW_TAG_GLYPH_SPACING) * FOLLOW_TAG_FONT_SCALE;
    let width = (label.len() as u32)
        .saturating_mul(glyph_advance)
        .saturating_add(FOLLOW_TAG_PADDING_X * 2);
    let height = FOLLOW_TAG_GLYPH_HEIGHT * FOLLOW_TAG_FONT_SCALE + FOLLOW_TAG_PADDING_Y * 2;
    (width.max(1), height.max(1))
}

#[allow(clippy::too_many_arguments)]
fn draw_glyph_5x7_scaled(
    rgba: &mut [u8],
    frame_width: u32,
    frame_offset_x: u32,
    frame_offset_y: u32,
    origin_x: u32,
    origin_y: u32,
    ch: char,
    color: [u8; 4],
    clip_right: u32,
    clip_bottom: u32,
) {
    let glyph = glyph_5x7(ch);
    for (row, pattern) in glyph.iter().enumerate() {
        for col in 0..FOLLOW_TAG_GLYPH_WIDTH {
            if (pattern >> (4 - col)) & 1 == 0 {
                continue;
            }

            for dy in 0..FOLLOW_TAG_FONT_SCALE {
                for dx in 0..FOLLOW_TAG_FONT_SCALE {
                    let x = origin_x
                        .saturating_add(col * FOLLOW_TAG_FONT_SCALE)
                        .saturating_add(dx);
                    let y = origin_y
                        .saturating_add(row as u32 * FOLLOW_TAG_FONT_SCALE)
                        .saturating_add(dy);
                    if x >= clip_right || y >= clip_bottom {
                        continue;
                    }

                    let offset =
                        ((((frame_offset_y + y) * frame_width) + frame_offset_x + x) * 4) as usize;
                    blend_rgba_over(&mut rgba[offset..offset + 4], color);
                }
            }
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_lowercase() {
        'a' => [
            0b01110, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001, 0b10001,
        ],
        'b' => [
            0b11110, 0b10001, 0b11110, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'c' => [
            0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111,
        ],
        'd' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'e' => [
            0b11111, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'f' => [
            0b11111, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000, 0b10000,
        ],
        'g' => [
            0b01111, 0b10000, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111,
        ],
        'h' => [
            0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001, 0b10001,
        ],
        'i' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b11111,
        ],
        'j' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'k' => [
            0b10001, 0b10010, 0b11100, 0b11000, 0b11100, 0b10010, 0b10001,
        ],
        'l' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'm' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'n' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'o' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'p' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'r' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        's' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        't' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'u' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'v' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'w' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'x' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b00001, 0b00001, 0b11110,
        ],
        '6' => [
            0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
        ],
        _ => [
            0b11111, 0b10001, 0b00100, 0b00100, 0b00100, 0b10001, 0b11111,
        ],
    }
}

#[allow(clippy::too_many_arguments)]
pub fn compose_page_overlay_frame(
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
    passive_highlights: &[PdfRect],
    active_highlight: Option<PdfRect>,
    selection_highlights: &[PdfRect],
    cursor_highlight: Option<PdfRect>,
    follow_tags: &[FollowTag],
) -> Option<PageOverlayFrame> {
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
        passive_highlights,
        active_highlight,
        selection_highlights,
        cursor_highlight,
        None,
        follow_tags,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compose_page_overlay_frame_with_indicator(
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
    passive_highlights: &[PdfRect],
    active_highlight: Option<PdfRect>,
    selection_highlights: &[PdfRect],
    cursor_highlight: Option<PdfRect>,
    indicator: Option<DestinationIndicator>,
    follow_tags: &[FollowTag],
) -> Option<PageOverlayFrame> {
    if visible_width == 0 || visible_height == 0 {
        return None;
    }

    let mut rects: Vec<([u32; 4], [u8; 4])> = Vec::new();
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    let mut push_rect = |bounds: PdfRect, color: [u8; 4]| {
        if let Some((left, top, right, bottom)) = project_pdf_rect_coords(
            bitmap_width,
            bitmap_height,
            crop_x,
            crop_y,
            page_bbox,
            bounds,
            visible_width,
            visible_height,
        ) {
            min_x = min_x.min(left);
            min_y = min_y.min(top);
            max_x = max_x.max(right);
            max_y = max_y.max(bottom);
            rects.push(([left, top, right, bottom], color));
        }
    };

    for bounds in passive_highlights {
        push_rect(*bounds, SEARCH_HIGHLIGHT_RGBA);
    }
    if let Some(bounds) = active_highlight {
        push_rect(bounds, ACTIVE_SEARCH_HIGHLIGHT_RGBA);
    }
    for bounds in selection_highlights {
        push_rect(*bounds, SELECTION_HIGHLIGHT_RGBA);
    }
    if let Some(bounds) = cursor_highlight {
        push_rect(bounds, CURSOR_HIGHLIGHT_RGBA);
    }
    let indicator_pixels = indicator.and_then(|indicator| {
        project_pdf_rect_coords(
            bitmap_width,
            bitmap_height,
            crop_x,
            crop_y,
            page_bbox,
            indicator.bounds,
            visible_width,
            visible_height,
        )
    });
    if let Some((left, top, right, bottom)) = indicator_pixels {
        min_x = min_x.min(left);
        min_y = min_y.min(top);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);
    }

    let mut projected_tags: Vec<(u32, u32, u32, u32, &FollowTag)> = Vec::new();
    for tag in follow_tags {
        if let Some((left, top, _, _)) = project_pdf_rect_coords(
            bitmap_width,
            bitmap_height,
            crop_x,
            crop_y,
            page_bbox,
            tag.bounds,
            visible_width,
            visible_height,
        ) {
            let (tag_w, tag_h) = follow_tag_badge_size(&tag.label);
            let bg_right = left.saturating_add(tag_w).min(visible_width);
            let bg_bottom = top.saturating_add(tag_h).min(visible_height);
            if left < bg_right && top < bg_bottom {
                min_x = min_x.min(left);
                min_y = min_y.min(top);
                max_x = max_x.max(bg_right);
                max_y = max_y.max(bg_bottom);
                projected_tags.push((left, top, bg_right, bg_bottom, tag));
            }
        }
    }

    if rects.is_empty() && projected_tags.is_empty() && indicator_pixels.is_none() {
        return None;
    }

    let width = max_x.saturating_sub(min_x);
    let height = max_y.saturating_sub(min_y);
    if width == 0 || height == 0 {
        return None;
    }

    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for ([left, top, right, bottom], color) in rects {
        for y in (top - min_y)..(bottom - min_y) {
            let row_start = (y * width) as usize;
            for x in (left - min_x)..(right - min_x) {
                let offset = (row_start + x as usize) * 4;
                blend_rgba_over(&mut rgba[offset..offset + 4], color);
            }
        }
    }

    let glyph_advance = (FOLLOW_TAG_GLYPH_WIDTH + FOLLOW_TAG_GLYPH_SPACING) * FOLLOW_TAG_FONT_SCALE;
    for (left, top, bg_right, bg_bottom, tag) in projected_tags {
        let local_left = left - min_x;
        let local_top = top - min_y;
        let local_right = bg_right - min_x;
        let local_bottom = bg_bottom - min_y;
        for y in local_top..local_bottom {
            let row_start = (y * width) as usize;
            for x in local_left..local_right {
                let offset = (row_start + x as usize) * 4;
                blend_rgba_over(&mut rgba[offset..offset + 4], FOLLOW_TAG_BG_RGBA);
            }
        }

        let mut cursor_x = local_left + FOLLOW_TAG_PADDING_X;
        let baseline_y = local_top + FOLLOW_TAG_PADDING_Y;
        for ch in tag.label.chars() {
            draw_glyph_5x7_scaled(
                &mut rgba,
                width,
                0,
                0,
                cursor_x,
                baseline_y,
                ch,
                FOLLOW_TAG_FG_RGBA,
                local_right,
                local_bottom,
            );
            cursor_x = cursor_x.saturating_add(glyph_advance);
        }
    }

    if indicator_pixels.is_some()
        && let Some(indicator) = indicator
        && let Some((left, top, right, bottom)) = project_pdf_rect_edges(
            bitmap_width,
            bitmap_height,
            crop_x,
            crop_y,
            page_bbox,
            indicator.bounds,
            visible_width,
            visible_height,
        )
    {
        draw_soft_circle(
            &mut rgba,
            width,
            left - min_x as i32,
            top - min_y as i32,
            right - min_x as i32,
            bottom - min_y as i32,
            [0, 0, width as i32, height as i32],
            indicator.opacity,
            indicator.color,
        );
    }

    let cell_w = u32::from(cell.width.max(1));
    let cell_h = u32::from(cell.height.max(1));
    let screen_x = u32::from(placement_col) * cell_w + u32::from(frame_offset_x) + min_x;
    let screen_y = u32::from(placement_row) * cell_h + u32::from(frame_offset_y) + min_y;

    Some(PageOverlayFrame {
        page_index,
        placement_col: (screen_x / cell_w) as u16,
        placement_row: (screen_y / cell_h) as u16,
        offset_x: (screen_x % cell_w) as u16,
        offset_y: (screen_y % cell_h) as u16,
        width,
        height,
        rgba,
    })
}

fn project_pdf_rect_to_visible_pixels(
    source: &RenderedPage,
    page_bbox: PdfRect,
    bounds: PdfRect,
    visible_width: u32,
    visible_height: u32,
) -> Option<(u32, u32, u32, u32)> {
    project_pdf_rect_coords(
        source.bitmap_width,
        source.bitmap_height,
        source.crop_x,
        source.crop_y,
        page_bbox,
        bounds,
        visible_width,
        visible_height,
    )
}

#[allow(clippy::too_many_arguments)]
fn project_pdf_rect_edges(
    bitmap_width: u32,
    bitmap_height: u32,
    crop_x: u32,
    crop_y: u32,
    page_bbox: PdfRect,
    bounds: PdfRect,
    visible_width: u32,
    visible_height: u32,
) -> Option<(i32, i32, i32, i32)> {
    if page_bbox.width <= 0.0
        || page_bbox.height <= 0.0
        || visible_width == 0
        || visible_height == 0
    {
        return None;
    }

    let scale_x = bitmap_width as f32 / page_bbox.width;
    let scale_y = bitmap_height as f32 / page_bbox.height;
    let projected_top = (page_bbox.height - (bounds.y + bounds.height)).max(0.0);
    let projected_bottom = (page_bbox.height - bounds.y).max(0.0);

    Some((
        (bounds.x * scale_x).floor() as i32 - crop_x as i32,
        (projected_top * scale_y).floor() as i32 - crop_y as i32,
        ((bounds.x + bounds.width) * scale_x).ceil() as i32 - crop_x as i32,
        (projected_bottom * scale_y).ceil() as i32 - crop_y as i32,
    ))
}

#[allow(clippy::too_many_arguments)]
fn project_pdf_rect_coords(
    bitmap_width: u32,
    bitmap_height: u32,
    crop_x: u32,
    crop_y: u32,
    page_bbox: PdfRect,
    bounds: PdfRect,
    visible_width: u32,
    visible_height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let (left, top, right, bottom) = project_pdf_rect_edges(
        bitmap_width,
        bitmap_height,
        crop_x,
        crop_y,
        page_bbox,
        bounds,
        visible_width,
        visible_height,
    )?;
    let clamped_left = left.max(0) as u32;
    let clamped_top = top.max(0) as u32;
    let clamped_right = right.max(0).min(visible_width as i32) as u32;
    let clamped_bottom = bottom.max(0).min(visible_height as i32) as u32;

    if clamped_left >= clamped_right || clamped_top >= clamped_bottom {
        return None;
    }

    Some((clamped_left, clamped_top, clamped_right, clamped_bottom))
}

fn blend_rgba_over(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3];
    if sa == 0 {
        return;
    }
    if sa == 255 || dst[3] == 0 {
        dst.copy_from_slice(&src);
        return;
    }
    if dst[3] == 255 {
        let sa_u = u32::from(sa);
        let inv_sa = 255 - sa_u;
        dst[0] = ((u32::from(src[0]) * sa_u + u32::from(dst[0]) * inv_sa + 127) / 255) as u8;
        dst[1] = ((u32::from(src[1]) * sa_u + u32::from(dst[1]) * inv_sa + 127) / 255) as u8;
        dst[2] = ((u32::from(src[2]) * sa_u + u32::from(dst[2]) * inv_sa + 127) / 255) as u8;
        return;
    }

    let src_alpha = f32::from(sa) / 255.0;
    let dst_alpha = f32::from(dst[3]) / 255.0;
    let out_alpha = src_alpha + dst_alpha * (1.0 - src_alpha);

    for channel in 0..3 {
        let src_channel = f32::from(src[channel]) / 255.0;
        let dst_channel = f32::from(dst[channel]) / 255.0;
        let out_channel = if out_alpha == 0.0 {
            0.0
        } else {
            (src_channel * src_alpha + dst_channel * dst_alpha * (1.0 - src_alpha)) / out_alpha
        };
        dst[channel] = (out_channel * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    dst[3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
}
