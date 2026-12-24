use ratatui::layout::Rect;
use termpdf::document::{Document, Page, PdfRect};
use termpdf::render::{
    ACTIVE_SEARCH_HIGHLIGHT_RGBA, CellPixels, DESTINATION_INDICATOR_RGB, DestinationIndicator,
    DocumentLayout, DocumentLayoutPage, FrameOffsets, OverlayPlacement, PageBitmapCache,
    PageBitmapKey, PageRenderCache, PageRenderInfo, RenderedPage, SEARCH_HIGHLIGHT_RGBA,
    ViewportOffset, ViewportPixels, build_document_layout, build_highlight_mask,
    build_page_render_plan, build_visible_page_plans, compose_page_overlay_frame,
    compose_page_overlay_frame_with_indicator, compose_visible_page_frame,
    compose_visible_page_frame_with_offsets, compose_visible_page_frame_with_offsets_and_indicator,
    current_page_for_scroll, invert_rgba_in_place, viewport_pixels,
};

#[test]
fn viewport_pixels_use_terminal_pixel_metrics_when_available() {
    let viewport = viewport_pixels(
        Rect::new(2, 3, 80, 20),
        crossterm::terminal::WindowSize {
            rows: 50,
            columns: 200,
            width: 1600,
            height: 1000,
        },
    );

    assert_eq!(
        viewport.cell,
        CellPixels {
            width: 8,
            height: 20
        }
    );
    assert_eq!(viewport.width, 640);
    assert_eq!(viewport.height, 400);
}

#[test]
fn viewport_pixels_fall_back_when_terminal_reports_zero_pixels() {
    let viewport = viewport_pixels(
        Rect::new(0, 0, 10, 5),
        crossterm::terminal::WindowSize {
            rows: 40,
            columns: 120,
            width: 0,
            height: 0,
        },
    );

    assert_eq!(
        viewport.cell,
        CellPixels {
            width: 8,
            height: 16
        }
    );
    assert_eq!(viewport.width, 80);
    assert_eq!(viewport.height, 80);
}

#[test]
fn build_page_render_plan_preserves_page_aspect_ratio() {
    let viewport = ViewportPixels {
        area: Rect::new(1, 1, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };

    let plan = build_page_render_plan(
        2,
        PdfRect::new(0.0, 0.0, 600.0, 800.0),
        viewport,
        1.0,
        ViewportOffset::default(),
    )
    .unwrap();

    assert_eq!(plan.page_index, 2);
    assert_eq!(plan.bitmap_width, 300);
    assert_eq!(plan.bitmap_height, 400);
    assert_eq!(plan.crop_width, 800);
    assert_eq!(plan.crop_height, 400);
    assert_eq!(plan.placement_columns, 100);
    assert_eq!(plan.placement_rows, 20);
    assert_eq!(plan.placement_col, 1);
    assert_eq!(plan.placement_row, 1);
}

#[test]
fn build_page_render_plan_zooms_bitmap_but_keeps_same_visible_crop() {
    let viewport = ViewportPixels {
        area: Rect::new(1, 1, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };

    let plan = build_page_render_plan(
        2,
        PdfRect::new(0.0, 0.0, 600.0, 800.0),
        viewport,
        2.0,
        ViewportOffset::default(),
    )
    .unwrap();

    assert_eq!(plan.bitmap_width, 600);
    assert_eq!(plan.bitmap_height, 800);
    assert_eq!(plan.crop_width, 800);
    assert_eq!(plan.crop_height, 400);
    assert_eq!(plan.placement_columns, 100);
    assert_eq!(plan.placement_rows, 20);
    assert_eq!(plan.placement_col, 1);
    assert_eq!(plan.placement_row, 1);
}

#[test]
fn build_page_render_plan_scales_down_below_100_percent() {
    let viewport = ViewportPixels {
        area: Rect::new(1, 1, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };

    let plan = build_page_render_plan(
        2,
        PdfRect::new(0.0, 0.0, 600.0, 800.0),
        viewport,
        0.5,
        ViewportOffset::default(),
    )
    .unwrap();

    assert_eq!(plan.bitmap_width, 150);
    assert_eq!(plan.bitmap_height, 200);
    assert_eq!(plan.crop_width, 800);
    assert_eq!(plan.crop_height, 400);
    assert_eq!(plan.placement_columns, 100);
    assert_eq!(plan.placement_rows, 20);
}

#[test]
fn build_page_render_plan_applies_viewport_offset_and_clamps_crop_origin() {
    let viewport = ViewportPixels {
        area: Rect::new(1, 1, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };

    let plan = build_page_render_plan(
        2,
        PdfRect::new(0.0, 0.0, 600.0, 800.0),
        viewport,
        2.0,
        ViewportOffset { x: 900, y: 700 },
    )
    .unwrap();

    assert_eq!(plan.bitmap_width, 600);
    assert_eq!(plan.bitmap_height, 800);
    assert_eq!(plan.crop_width, 800);
    assert_eq!(plan.crop_height, 400);
    assert_eq!(plan.crop_x, 0);
    assert_eq!(plan.crop_y, 400);
    assert_eq!(plan.placement_col, 1);
    assert_eq!(plan.placement_row, 1);
}

#[test]
fn build_page_render_plan_centers_page_inside_viewport() {
    let viewport = ViewportPixels {
        area: Rect::new(10, 5, 30, 20),
        cell: CellPixels {
            width: 8,
            height: 16,
        },
        cell_pixels_known: true,
        width: 240,
        height: 320,
    };

    let plan = build_page_render_plan(
        0,
        PdfRect::new(0.0, 0.0, 100.0, 100.0),
        viewport,
        1.0,
        ViewportOffset::default(),
    )
    .unwrap();

    assert_eq!(plan.crop_width, 240);
    assert_eq!(plan.crop_height, 320);
    assert_eq!(plan.placement_columns, 30);
    assert_eq!(plan.placement_rows, 20);
    assert_eq!(plan.placement_col, 10);
    assert_eq!(plan.placement_row, 5);
}

#[test]
fn build_page_render_plan_zoom_is_anchored_to_viewport_center() {
    let viewport = ViewportPixels {
        area: Rect::new(0, 0, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };

    let plan = build_page_render_plan(
        0,
        PdfRect::new(0.0, 0.0, 600.0, 800.0),
        viewport,
        2.0,
        ViewportOffset { x: 0, y: 0 },
    )
    .unwrap();

    assert_eq!(plan.crop_width, 800);
    assert_eq!(plan.crop_height, 400);
    assert_eq!(plan.crop_x, 0);
    assert_eq!(plan.crop_y, 0);
}

#[test]
fn build_document_layout_stacks_pages_vertically() {
    let document = Document {
        outline: Vec::new(),
        pages: vec![
            Page::from_text(0, &["alpha", "beta"]),
            Page::from_text(1, &["gamma"]),
        ],
    };
    let viewport = ViewportPixels {
        area: Rect::new(0, 0, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };

    let layout = build_document_layout(&document, viewport, 1.0);

    assert_eq!(layout.pages.len(), 2);
    assert_eq!(layout.pages[0].doc_y, 0);
    assert!(layout.pages[1].doc_y > layout.pages[0].bitmap_height);
    assert!(layout.total_height >= layout.pages[1].doc_y + layout.pages[1].bitmap_height);
}

#[test]
fn current_page_for_scroll_uses_viewport_center() {
    let document = Document {
        outline: Vec::new(),
        pages: vec![
            Page::from_text(0, &["alpha", "beta"]),
            Page::from_text(1, &["gamma"]),
        ],
    };
    let viewport = ViewportPixels {
        area: Rect::new(0, 0, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };
    let layout = build_document_layout(&document, viewport, 1.0);

    assert_eq!(current_page_for_scroll(&layout, 0, viewport.height), 0);
    assert_eq!(
        current_page_for_scroll(&layout, layout.pages[1].doc_y, viewport.height),
        1
    );
}

#[test]
fn build_visible_page_plans_only_returns_pages_with_visible_clipped_region() {
    let document = Document {
        outline: Vec::new(),
        pages: (0..12)
            .map(|page| Page::from_text(page, &["alpha", "beta"]))
            .collect(),
    };
    let viewport = ViewportPixels {
        area: Rect::new(0, 0, 100, 20),
        cell: CellPixels {
            width: 8,
            height: 20,
        },
        cell_pixels_known: true,
        width: 800,
        height: 400,
    };
    let layout = build_document_layout(&document, viewport, 1.0);
    let scroll_y = layout.pages[6].doc_y;

    let plans = build_visible_page_plans(&layout, viewport, ViewportOffset { x: 0, y: scroll_y });

    assert_eq!(plans.len(), 1);
    assert!(plans.iter().any(|plan| plan.page_index == 6));
}

#[test]
fn render_cache_reuses_existing_bitmap_for_same_plan() {
    let key = PageRenderInfo {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 640,
        bitmap_height: 480,
        crop_x: 0,
        crop_y: 0,
        crop_width: 640,
        crop_height: 480,
        placement_columns: 80,
        placement_rows: 30,
    };
    let mut cache = PageRenderCache::default();
    let mut renders = 0;

    let first = cache
        .get_or_insert_with(key, || {
            renders += 1;
            Ok::<_, ()>(RenderedPage {
                page_index: 0,
                placement_col: 0,
                placement_row: 0,
                bitmap_width: 640,
                bitmap_height: 480,
                crop_x: 0,
                crop_y: 0,
                crop_width: 640,
                crop_height: 480,
                placement_columns: 80,
                placement_rows: 30,
                rgba: vec![1, 2, 3, 4],
            })
        })
        .unwrap()
        .rgba
        .clone();
    let second = cache
        .get_or_insert_with(key, || {
            renders += 1;
            Ok::<_, ()>(RenderedPage {
                page_index: 0,
                placement_col: 0,
                placement_row: 0,
                bitmap_width: 640,
                bitmap_height: 480,
                crop_x: 0,
                crop_y: 0,
                crop_width: 640,
                crop_height: 480,
                placement_columns: 80,
                placement_rows: 30,
                rgba: vec![9, 9, 9, 9],
            })
        })
        .unwrap()
        .rgba
        .clone();

    assert_eq!(renders, 1);
    assert_eq!(first, second);
}

#[test]
fn render_cache_misses_when_target_size_changes() {
    let first_key = PageRenderInfo {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 640,
        bitmap_height: 480,
        crop_x: 0,
        crop_y: 0,
        crop_width: 640,
        crop_height: 480,
        placement_columns: 80,
        placement_rows: 30,
    };
    let second_key = PageRenderInfo {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 800,
        bitmap_height: 600,
        crop_x: 0,
        crop_y: 0,
        crop_width: 800,
        crop_height: 600,
        placement_columns: 100,
        placement_rows: 38,
    };
    let mut cache = PageRenderCache::default();
    let mut renders = 0;

    cache
        .get_or_insert_with(first_key, || {
            renders += 1;
            Ok::<_, ()>(RenderedPage {
                page_index: 0,
                placement_col: 0,
                placement_row: 0,
                bitmap_width: 640,
                bitmap_height: 480,
                crop_x: 0,
                crop_y: 0,
                crop_width: 640,
                crop_height: 480,
                placement_columns: 80,
                placement_rows: 30,
                rgba: vec![1, 2, 3, 4],
            })
        })
        .unwrap();
    cache
        .get_or_insert_with(second_key, || {
            renders += 1;
            Ok::<_, ()>(RenderedPage {
                page_index: 0,
                placement_col: 0,
                placement_row: 0,
                bitmap_width: 800,
                bitmap_height: 600,
                crop_x: 0,
                crop_y: 0,
                crop_width: 800,
                crop_height: 600,
                placement_columns: 100,
                placement_rows: 38,
                rgba: vec![5, 6, 7, 8],
            })
        })
        .unwrap();

    assert_eq!(renders, 2);
}

#[test]
fn render_cache_evicts_least_recently_used_entry() {
    let mut cache = PageRenderCache::with_capacity(2);
    let first = PageRenderInfo {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 100,
        bitmap_height: 100,
        crop_x: 0,
        crop_y: 0,
        crop_width: 100,
        crop_height: 100,
        placement_columns: 10,
        placement_rows: 10,
    };
    let second = PageRenderInfo {
        page_index: 1,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 100,
        bitmap_height: 100,
        crop_x: 0,
        crop_y: 0,
        crop_width: 100,
        crop_height: 100,
        placement_columns: 10,
        placement_rows: 10,
    };
    let third = PageRenderInfo {
        page_index: 2,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 100,
        bitmap_height: 100,
        crop_x: 0,
        crop_y: 0,
        crop_width: 100,
        crop_height: 100,
        placement_columns: 10,
        placement_rows: 10,
    };

    for key in [first, second, third] {
        cache
            .get_or_insert_with(key, || {
                Ok::<_, ()>(RenderedPage {
                    page_index: key.page_index,
                    placement_col: 0,
                    placement_row: 0,
                    bitmap_width: key.bitmap_width,
                    bitmap_height: key.bitmap_height,
                    crop_x: key.crop_x,
                    crop_y: key.crop_y,
                    crop_width: key.crop_width,
                    crop_height: key.crop_height,
                    placement_columns: key.placement_columns,
                    placement_rows: key.placement_rows,
                    rgba: vec![key.page_index as u8],
                })
            })
            .unwrap();
    }

    assert!(!cache.contains(first));
    assert!(cache.contains(second));
    assert!(cache.contains(third));
}

#[test]
fn build_highlight_mask_creates_transparent_padding_around_match() {
    let overlay = OverlayPlacement {
        cell_x: 10,
        cell_y: 5,
        columns: 2,
        rows: 1,
        offset_x: 2,
        offset_y: 3,
        width_px: 10,
        height_px: 4,
        cell: CellPixels {
            width: 8,
            height: 10,
        },
    };

    let mask = build_highlight_mask(0, overlay, [1, 2, 3, 4]).unwrap();

    assert_eq!(mask.bitmap_width, 16);
    assert_eq!(mask.bitmap_height, 10);
    assert_eq!(mask.crop_width, 16);
    assert_eq!(mask.crop_height, 10);
    assert_eq!(&mask.rgba[0..4], &[0, 0, 0, 0]);
    let highlighted = (((3u32 * 16) + 2) * 4) as usize;
    assert_eq!(&mask.rgba[highlighted..highlighted + 4], &[1, 2, 3, 4]);
}

#[test]
fn active_highlight_color_is_more_opaque_than_passive() {
    assert!(ACTIVE_SEARCH_HIGHLIGHT_RGBA[3] > SEARCH_HIGHLIGHT_RGBA[3]);
}

#[test]
fn invert_rgba_in_place_flips_rgb_but_preserves_alpha() {
    let mut bytes = vec![10, 20, 30, 40, 0, 128, 255, 77];

    invert_rgba_in_place(&mut bytes);

    assert_eq!(bytes, vec![245, 235, 225, 40, 255, 127, 0, 77]);
}

#[test]
fn compose_visible_page_frame_ignores_highlights_outside_current_crop() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 200,
        bitmap_height: 100,
        crop_x: 0,
        crop_y: 0,
        crop_width: 100,
        crop_height: 50,
        placement_columns: 10,
        placement_rows: 5,
        rgba: vec![255; 200 * 100 * 4],
    };

    let frame = compose_visible_page_frame(
        &source,
        PdfRect::new(0.0, 0.0, 200.0, 100.0),
        CellPixels {
            width: 10,
            height: 10,
        },
        false,
        &[PdfRect::new(150.0, 75.0, 20.0, 10.0)],
        None,
        &[],
        None,
        &[],
    );

    assert!(frame.rgba.iter().all(|value| *value == 255));
}

#[test]
fn compose_visible_page_frame_changes_with_crop_at_zoom_over_100() {
    let mut rgba = vec![0u8; 4 * 4 * 4];
    for y in 0..4u32 {
        for x in 0..4u32 {
            let i = ((y * 4 + x) * 4) as usize;
            rgba[i] = (x * 40) as u8;
            rgba[i + 1] = (y * 40) as u8;
            rgba[i + 2] = 0;
            rgba[i + 3] = 255;
        }
    }

    let left = compose_visible_page_frame(
        &RenderedPage {
            page_index: 0,
            placement_col: 0,
            placement_row: 0,
            bitmap_width: 4,
            bitmap_height: 4,
            crop_x: 0,
            crop_y: 0,
            crop_width: 2,
            crop_height: 2,
            placement_columns: 2,
            placement_rows: 2,
            rgba: rgba.clone(),
        },
        PdfRect::new(0.0, 0.0, 4.0, 4.0),
        CellPixels {
            width: 1,
            height: 1,
        },
        false,
        &[],
        None,
        &[],
        None,
        &[],
    );
    let right = compose_visible_page_frame(
        &RenderedPage {
            page_index: 0,
            placement_col: 0,
            placement_row: 0,
            bitmap_width: 4,
            bitmap_height: 4,
            crop_x: 2,
            crop_y: 0,
            crop_width: 2,
            crop_height: 2,
            placement_columns: 2,
            placement_rows: 2,
            rgba,
        },
        PdfRect::new(0.0, 0.0, 4.0, 4.0),
        CellPixels {
            width: 1,
            height: 1,
        },
        false,
        &[],
        None,
        &[],
        None,
        &[],
    );

    assert_ne!(left.rgba, right.rgba);
}

#[test]
fn compose_visible_page_frame_maps_pdf_y_from_bottom_origin() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 100,
        bitmap_height: 100,
        crop_x: 0,
        crop_y: 0,
        crop_width: 100,
        crop_height: 100,
        placement_columns: 10,
        placement_rows: 10,
        rgba: vec![0; 100 * 100 * 4],
    };

    let frame = compose_visible_page_frame(
        &source,
        PdfRect::new(0.0, 0.0, 100.0, 100.0),
        CellPixels {
            width: 10,
            height: 10,
        },
        false,
        &[PdfRect::new(0.0, 0.0, 10.0, 10.0)],
        None,
        &[],
        None,
        &[],
    );

    let top_left = 0usize;
    let bottom_left = ((90 * 100) * 4) as usize;
    assert_eq!(&frame.rgba[top_left..top_left + 4], &[0, 0, 0, 0]);
    assert_ne!(&frame.rgba[bottom_left..bottom_left + 4], &[0, 0, 0, 0]);
}

#[test]
fn compose_visible_page_frame_crops_to_visible_region_and_pads_to_cell_boundary() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 3,
        placement_row: 4,
        bitmap_width: 4,
        bitmap_height: 2,
        crop_x: 1,
        crop_y: 0,
        crop_width: 2,
        crop_height: 1,
        placement_columns: 2,
        placement_rows: 1,
        rgba: vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255, 130, 140, 150,
            255, 160, 170, 180, 255, 190, 200, 210, 255, 220, 230, 240, 255,
        ],
    };

    let frame = compose_visible_page_frame(
        &source,
        PdfRect::new(0.0, 0.0, 4.0, 2.0),
        CellPixels {
            width: 2,
            height: 2,
        },
        false,
        &[],
        None,
        &[],
        None,
        &[],
    );

    assert_eq!(frame.bitmap_width, 4);
    assert_eq!(frame.bitmap_height, 2);
    assert_eq!(frame.crop_x, 0);
    assert_eq!(frame.crop_y, 0);
    assert_eq!(frame.crop_width, 4);
    assert_eq!(frame.crop_height, 2);
    assert_eq!(&frame.rgba[0..8], &[0, 0, 0, 0, 40, 50, 60, 255]);
    assert_eq!(&frame.rgba[8..16], &[70, 80, 90, 255, 0, 0, 0, 0]);
}

#[test]
fn compose_visible_page_frame_respects_explicit_frame_offsets() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 3,
        placement_row: 4,
        bitmap_width: 4,
        bitmap_height: 2,
        crop_x: 1,
        crop_y: 0,
        crop_width: 2,
        crop_height: 1,
        placement_columns: 2,
        placement_rows: 1,
        rgba: vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255, 130, 140, 150,
            255, 160, 170, 180, 255, 190, 200, 210, 255, 220, 230, 240, 255,
        ],
    };

    let frame = compose_visible_page_frame_with_offsets(
        &source,
        PdfRect::new(0.0, 0.0, 4.0, 2.0),
        CellPixels {
            width: 2,
            height: 2,
        },
        false,
        &[],
        None,
        &[],
        None,
        &[],
        Some(FrameOffsets { x: 1, y: 0 }),
    );

    assert_eq!(&frame.rgba[4..12], &[40, 50, 60, 255, 70, 80, 90, 255]);
}

#[test]
fn compose_visible_page_frame_centers_narrow_page_in_viewport() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 10,
        placement_row: 5,
        bitmap_width: 2,
        bitmap_height: 4,
        crop_x: 0,
        crop_y: 0,
        crop_width: 2,
        crop_height: 4,
        placement_columns: 4,
        placement_rows: 4,
        rgba: [255, 0, 0, 255].repeat(8),
    };

    let frame = compose_visible_page_frame(
        &source,
        PdfRect::new(0.0, 0.0, 2.0, 4.0),
        CellPixels {
            width: 1,
            height: 1,
        },
        false,
        &[],
        None,
        &[],
        None,
        &[],
    );

    assert_eq!(&frame.rgba[0..4], &[0, 0, 0, 0]);
    assert_eq!(&frame.rgba[4..8], &[255, 0, 0, 255]);
    assert_eq!(&frame.rgba[8..12], &[255, 0, 0, 255]);
    assert_eq!(&frame.rgba[12..16], &[0, 0, 0, 0]);
}

#[test]
fn compose_visible_page_frame_applies_dark_mode_and_search_highlights() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 4,
        bitmap_height: 2,
        crop_x: 0,
        crop_y: 0,
        crop_width: 4,
        crop_height: 2,
        placement_columns: 2,
        placement_rows: 1,
        rgba: [20, 40, 60, 255].repeat(8),
    };

    let frame = compose_visible_page_frame(
        &source,
        PdfRect::new(0.0, 0.0, 4.0, 2.0),
        CellPixels {
            width: 2,
            height: 2,
        },
        true,
        &[PdfRect::new(0.0, 0.0, 2.0, 1.0)],
        Some(PdfRect::new(2.0, 0.0, 2.0, 1.0)),
        &[],
        None,
        &[],
    );

    assert_eq!(&frame.rgba[0..4], &[235, 215, 195, 255]);
    assert_eq!(&frame.rgba[8..12], &[235, 215, 195, 255]);
    assert_ne!(&frame.rgba[16..20], &[235, 215, 195, 255]);
}

#[test]
fn compose_visible_page_frame_applies_selection_and_cursor_highlights() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 10,
        bitmap_height: 10,
        crop_x: 0,
        crop_y: 0,
        crop_width: 10,
        crop_height: 10,
        placement_columns: 10,
        placement_rows: 10,
        rgba: [10, 20, 30, 255].repeat(10 * 10),
    };

    let frame = compose_visible_page_frame(
        &source,
        PdfRect::new(0.0, 0.0, 10.0, 10.0),
        CellPixels {
            width: 1,
            height: 1,
        },
        false,
        &[],
        None,
        &[PdfRect::new(0.0, 0.0, 2.0, 2.0)],
        Some(PdfRect::new(5.0, 5.0, 3.0, 3.0)),
        &[],
    );

    let selection_pixel = ((8 * 10) * 4) as usize;
    let cursor_pixel = ((3 * 10 + 6) * 4) as usize;
    let outside_cursor_pixel = ((3 * 10 + 4) * 4) as usize;
    assert_ne!(
        &frame.rgba[selection_pixel..selection_pixel + 4],
        &[10, 20, 30, 255]
    );
    assert_eq!(
        &frame.rgba[cursor_pixel..cursor_pixel + 4],
        &frame.rgba[selection_pixel..selection_pixel + 4]
    );
    assert_eq!(
        &frame.rgba[outside_cursor_pixel..outside_cursor_pixel + 4],
        &[10, 20, 30, 255]
    );
}

#[test]
fn compose_page_overlay_frame_returns_none_when_no_overlays_visible() {
    let overlay = compose_page_overlay_frame(
        0,
        200,
        400,
        0,
        0,
        200,
        200,
        1,
        1,
        0,
        0,
        PdfRect::new(0.0, 0.0, 200.0, 400.0),
        CellPixels {
            width: 10,
            height: 20,
        },
        &[PdfRect::new(10.0, 10.0, 20.0, 20.0)], // outside crop_y=0..200 (near bottom y=10..30 => top=370..390)
        None,
        &[],
        None,
        &[],
    );
    assert!(overlay.is_none());
}

#[test]
fn compose_page_overlay_frame_tight_crops_around_cursor() {
    let overlay = compose_page_overlay_frame(
        0,
        200,
        200,
        0,
        0,
        200,
        200,
        2,
        3,
        4,
        6,
        PdfRect::new(0.0, 0.0, 200.0, 200.0),
        CellPixels {
            width: 10,
            height: 20,
        },
        &[],
        None,
        &[],
        Some(PdfRect::new(25.0, 170.0, 12.0, 15.0)), // y=170..185 => screen top=15..30
        &[],
    )
    .expect("cursor overlay should be built");

    assert_eq!(overlay.width, 12);
    assert_eq!(overlay.height, 15);
    assert_eq!(overlay.rgba.len(), 12 * 15 * 4);
    // screen_x = 2*10 + 4 + 25 = 49 => col=4, offset_x=9
    // screen_y = 3*20 + 6 + 15 = 81 => row=4, offset_y=1
    assert_eq!(overlay.placement_col, 4);
    assert_eq!(overlay.offset_x, 9);
    assert_eq!(overlay.placement_row, 4);
    assert_eq!(overlay.offset_y, 1);
}

#[test]
fn current_page_for_scroll_binary_search_matches_large_layout() {
    let pages = (0..50)
        .map(|i| DocumentLayoutPage {
            page_index: i,
            doc_y: i as u32 * 524,
            bitmap_width: 400,
            bitmap_height: 500,
        })
        .collect();
    let layout = DocumentLayout {
        pages,
        total_height: 50 * 524 - 24,
    };

    assert_eq!(current_page_for_scroll(&layout, 0, 500), 0);
    assert_eq!(current_page_for_scroll(&layout, 25 * 524, 500), 25);
    assert_eq!(current_page_for_scroll(&layout, 49 * 524, 500), 49);
}

#[test]
fn page_bitmap_cache_evicts_lru_and_hits_on_touch() {
    let mut cache = PageBitmapCache::with_capacity(2);
    let k0 = PageBitmapKey {
        page_index: 0,
        bitmap_width: 10,
        bitmap_height: 10,
        dark_mode: false,
    };
    let k1 = PageBitmapKey {
        page_index: 1,
        ..k0
    };
    let k2 = PageBitmapKey {
        page_index: 2,
        ..k0
    };
    cache.insert(k0, std::sync::Arc::from(vec![0u8; 4]));
    cache.insert(k1, std::sync::Arc::from(vec![1u8; 4]));
    // Touch k0 so k1 becomes LRU.
    assert!(cache.get(k0).is_some());
    cache.insert(k2, std::sync::Arc::from(vec![2u8; 4]));

    assert!(cache.contains(k0));
    assert!(!cache.contains(k1));
    assert!(cache.contains(k2));
}

#[test]
fn compose_visible_page_frame_draws_a_localized_destination_indicator() {
    let source = RenderedPage {
        page_index: 0,
        placement_col: 0,
        placement_row: 0,
        bitmap_width: 100,
        bitmap_height: 100,
        crop_x: 0,
        crop_y: 0,
        crop_width: 100,
        crop_height: 100,
        placement_columns: 10,
        placement_rows: 10,
        rgba: vec![255; 100 * 100 * 4],
    };
    let indicator = DestinationIndicator {
        bounds: PdfRect::new(40.0, 40.0, 20.0, 20.0),
        opacity: 0.45,
        color: DESTINATION_INDICATOR_RGB,
    };

    let frame = compose_visible_page_frame_with_offsets_and_indicator(
        &source,
        PdfRect::new(0.0, 0.0, 100.0, 100.0),
        CellPixels {
            width: 10,
            height: 10,
        },
        false,
        &[],
        None,
        &[],
        None,
        Some(indicator),
        &[],
        None,
    );

    let pixel = |x: usize, y: usize| {
        let index = (y * 100 + x) * 4;
        &frame.rgba[index..index + 4]
    };
    assert_ne!(pixel(50, 50), [255, 255, 255, 255]);
    assert_ne!(pixel(45, 45), [255, 255, 255, 255]);
    assert_eq!(pixel(10, 50), [255, 255, 255, 255]);
}

#[test]
fn destination_indicator_has_a_uniform_inner_half_and_soft_outer_fade() {
    let overlay = compose_page_overlay_frame_with_indicator(
        0,
        44,
        44,
        0,
        0,
        44,
        44,
        0,
        0,
        0,
        0,
        PdfRect::new(0.0, 0.0, 44.0, 44.0),
        CellPixels {
            width: 1,
            height: 1,
        },
        &[],
        None,
        &[],
        None,
        Some(DestinationIndicator {
            bounds: PdfRect::new(0.0, 0.0, 44.0, 44.0),
            opacity: 0.45,
            color: DESTINATION_INDICATOR_RGB,
        }),
        &[],
    )
    .expect("indicator overlay");

    let alpha = |x: usize, y: usize| overlay.rgba[(y * 44 + x) * 4 + 3];
    assert_eq!(alpha(22, 22), 115);
    assert_eq!(alpha(30, 22), 115);
    let outer = alpha(38, 22);
    assert!(outer > 0 && outer < 115, "outer alpha {outer}");
}

#[test]
fn destination_indicator_honors_a_custom_rgb_color() {
    let overlay = compose_page_overlay_frame_with_indicator(
        0,
        10,
        10,
        0,
        0,
        10,
        10,
        0,
        0,
        0,
        0,
        PdfRect::new(0.0, 0.0, 10.0, 10.0),
        CellPixels {
            width: 1,
            height: 1,
        },
        &[],
        None,
        &[],
        None,
        Some(DestinationIndicator {
            bounds: PdfRect::new(0.0, 0.0, 10.0, 10.0),
            opacity: 0.45,
            color: [0xE9, 0x9C, 0x26],
        }),
        &[],
    )
    .expect("indicator overlay");

    let center = (((5 * 10) + 5) * 4) as usize;
    assert_eq!(&overlay.rgba[center..center + 3], &[0xE9, 0x9C, 0x26]);
    assert_eq!(overlay.rgba[center + 3], 115);
}
