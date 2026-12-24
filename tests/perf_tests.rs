use std::path::Path;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use termpdf::app::App;
use termpdf::kitty::{
    KittyPageCrop, KittyTransport, LayeredRendererState, RendererState, wrap_command_for_transport,
};
use termpdf::pdf::PdfBackend;
use termpdf::render::{
    CellPixels, FrameOffsets, PageBitmapKey, PageRenderPlan, ViewportOffset, ViewportPixels,
    build_document_layout, build_visible_page_plans, compose_page_overlay_frame,
    compose_visible_page_frame_with_offsets,
};

#[test]
#[ignore = "benchmark helper run manually with --ignored --nocapture"]
fn bench_compare_legacy_vs_layered_pipeline() {
    let pdf_path = Path::new("case/SyzSpec.pdf");
    if !pdf_path.exists() {
        eprintln!("skipping benchmark: case/SyzSpec.pdf not found");
        return;
    }

    let backend = PdfBackend::new(None).expect("load pdfium");
    let viewport = ViewportPixels {
        area: Rect::new(1, 1, 160, 48),
        cell: CellPixels {
            width: 10,
            height: 20,
        },
        cell_pixels_known: true,
        width: 1600,
        height: 960,
    };

    // --- 1. Legacy RendererState path (now already boosted by PageBitmapCache) ---
    let mut session = backend.open_session(pdf_path).expect("open SyzSpec.pdf");
    let mut app = App::new(session.document().clone());
    let mut renderer_state = RendererState::default();
    let mut legacy_scroll_bytes = 0usize;
    let start_legacy_scroll = Instant::now();
    for step in 0..30u32 {
        let layout = build_document_layout(app.document(), viewport, 1.0);
        let plans =
            build_visible_page_plans(&layout, viewport, ViewportOffset { x: 0, y: step * 48 });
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
                .expect("render page");
            frames.push(compose_visible_page_frame_with_offsets(
                rendered,
                page_bbox,
                viewport.cell,
                false,
                &[],
                None,
                &[],
                None,
                &[],
                Some(FrameOffsets {
                    x: u32::from(plan.frame_offset_x),
                    y: u32::from(plan.frame_offset_y),
                }),
            ));
        }
        for cmd in renderer_state.prepare_commands(&frames) {
            legacy_scroll_bytes += wrap_command_for_transport(&cmd, KittyTransport::Direct).len();
        }
        renderer_state.confirm_commands_written();
    }
    let legacy_scroll_elapsed = start_legacy_scroll.elapsed();

    let mut legacy_cursor_bytes = 0usize;
    let start_legacy_cursor = Instant::now();
    for _ in 0..20 {
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        let layout = build_document_layout(app.document(), viewport, 1.0);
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
                .expect("render page");
            let cursor_highlight = app.cursor_bounds_for_page(plan.page_index);
            frames.push(compose_visible_page_frame_with_offsets(
                rendered,
                page_bbox,
                viewport.cell,
                false,
                &[],
                None,
                &[],
                cursor_highlight,
                &[],
                Some(FrameOffsets {
                    x: u32::from(plan.frame_offset_x),
                    y: u32::from(plan.frame_offset_y),
                }),
            ));
        }
        for cmd in renderer_state.prepare_commands(&frames) {
            legacy_cursor_bytes += wrap_command_for_transport(&cmd, KittyTransport::Direct).len();
        }
        renderer_state.confirm_commands_written();
    }
    let legacy_cursor_elapsed = start_legacy_cursor.elapsed();

    // --- 2. New LayeredRendererState + PageBitmapCache + tight overlay path ---
    let mut session2 = backend.open_session(pdf_path).expect("open SyzSpec.pdf");
    let mut app2 = App::new(session2.document().clone());
    let mut layered = LayeredRendererState::default();
    let mut layered_scroll_bytes = 0usize;
    let mut layered_steady_scroll_bytes = 0usize;
    let mut out = Vec::with_capacity(16 * 1024);

    let start_layered_scroll = Instant::now();
    let mut start_steady = None;
    for step in 0..30u32 {
        if step == 1 {
            start_steady = Some(Instant::now());
        }
        let layout = build_document_layout(app2.document(), viewport, 1.0);
        let plans =
            build_visible_page_plans(&layout, viewport, ViewportOffset { x: 0, y: step * 48 });
        let mut pages = Vec::with_capacity(plans.len());
        for plan in &plans {
            let rgba = session2
                .render_page_bitmap(
                    plan.page_index,
                    plan.bitmap_width,
                    plan.bitmap_height,
                    false,
                )
                .expect("render bitmap");
            pages.push((plan, rgba));
        }
        let crops = pages
            .iter()
            .map(|(plan, rgba)| KittyPageCrop {
                key: PageBitmapKey {
                    page_index: plan.page_index,
                    bitmap_width: plan.bitmap_width,
                    bitmap_height: plan.bitmap_height,
                    dark_mode: false,
                },
                rgba,
                crop_x: plan.crop_x,
                crop_y: plan.crop_y,
                crop_width: plan.crop_width,
                crop_height: plan.crop_height,
                placement_col: plan.placement_col,
                placement_row: plan.placement_row,
                frame_offset_x: plan.frame_offset_x,
                frame_offset_y: plan.frame_offset_y,
            })
            .collect::<Vec<_>>();
        out.clear();
        layered
            .write_frame(&crops, &[], KittyTransport::Direct, &mut out)
            .expect("write frame");
        layered.confirm_commands_written();
        layered_scroll_bytes += out.len();
        if step >= 1 {
            layered_steady_scroll_bytes += out.len();
        }
    }
    let layered_scroll_elapsed = start_layered_scroll.elapsed();
    let layered_steady_elapsed = start_steady.unwrap().elapsed();

    let mut layered_cursor_bytes = 0usize;
    let start_layered_cursor = Instant::now();
    for _ in 0..20 {
        app2.handle_key(KeyEvent::from(KeyCode::Char('j')));
        let layout = build_document_layout(app2.document(), viewport, 1.0);
        let plans = build_visible_page_plans(&layout, viewport, app2.viewport_offset());
        let mut pages = Vec::with_capacity(plans.len());
        let mut overlays = Vec::new();
        for plan in &plans {
            let page_bbox = app2.document().pages[plan.page_index].bbox;
            let rgba = session2
                .render_page_bitmap(
                    plan.page_index,
                    plan.bitmap_width,
                    plan.bitmap_height,
                    false,
                )
                .expect("render bitmap");
            if let Some(overlay) = compose_page_overlay_frame(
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
                &[],
                None,
                &[],
                app2.cursor_bounds_for_page(plan.page_index),
                &[],
            ) {
                overlays.push(overlay);
            }
            pages.push((plan, rgba));
        }
        let crops = pages
            .iter()
            .map(|(plan, rgba)| KittyPageCrop {
                key: PageBitmapKey {
                    page_index: plan.page_index,
                    bitmap_width: plan.bitmap_width,
                    bitmap_height: plan.bitmap_height,
                    dark_mode: false,
                },
                rgba,
                crop_x: plan.crop_x,
                crop_y: plan.crop_y,
                crop_width: plan.crop_width,
                crop_height: plan.crop_height,
                placement_col: plan.placement_col,
                placement_row: plan.placement_row,
                frame_offset_x: plan.frame_offset_x,
                frame_offset_y: plan.frame_offset_y,
            })
            .collect::<Vec<_>>();
        out.clear();
        layered
            .write_frame(&crops, &overlays, KittyTransport::Direct, &mut out)
            .expect("write frame");
        layered.confirm_commands_written();
        layered_cursor_bytes += out.len();
    }
    let layered_cursor_elapsed = start_layered_cursor.elapsed();

    eprintln!(
        "FALLBACK(+BitmapCache) scroll(30): {:?} ({:.2} ms/step), bytes={} ({:.2} KB/step)",
        legacy_scroll_elapsed,
        legacy_scroll_elapsed.as_secs_f64() * 1000.0 / 30.0,
        legacy_scroll_bytes,
        legacy_scroll_bytes as f64 / 1024.0 / 30.0,
    );
    eprintln!(
        "FALLBACK(+BitmapCache) cursor(20): {:?} ({:.2} ms/step), bytes={} ({:.2} KB/step)",
        legacy_cursor_elapsed,
        legacy_cursor_elapsed.as_secs_f64() * 1000.0 / 20.0,
        legacy_cursor_bytes,
        legacy_cursor_bytes as f64 / 1024.0 / 20.0,
    );
    eprintln!(
        "LAYERED(Phase1+2) scroll(30 total): {:?} ({:.2} ms/step), bytes={} ({:.2} KB/step)",
        layered_scroll_elapsed,
        layered_scroll_elapsed.as_secs_f64() * 1000.0 / 30.0,
        layered_scroll_bytes,
        layered_scroll_bytes as f64 / 1024.0 / 30.0,
    );
    eprintln!(
        "LAYERED(Phase1+2) scroll(29 steady): {:?} ({:.4} ms/step), bytes={} ({:.2} B/step)",
        layered_steady_elapsed,
        layered_steady_elapsed.as_secs_f64() * 1000.0 / 29.0,
        layered_steady_scroll_bytes,
        layered_steady_scroll_bytes as f64 / 29.0,
    );
    eprintln!(
        "LAYERED(Phase1+2) cursor(20): {:?} ({:.2} ms/step), bytes={} ({:.2} KB/step)",
        layered_cursor_elapsed,
        layered_cursor_elapsed.as_secs_f64() * 1000.0 / 20.0,
        layered_cursor_bytes,
        layered_cursor_bytes as f64 / 1024.0 / 20.0,
    );
}
