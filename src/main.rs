use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent};
use termpdf::app::{App, RunOptions, run};
use termpdf::cli::{ExtractOptions, GrepOptions, TermpdfCommand, write_shell_completions};
use termpdf::layout::{
    LayoutGrepOptions, LayoutPack, LayoutWriteOptions, SourceMetadata, grep_layout_pack,
};
use termpdf::pdf::{PdfBackend, PdfBackendOptions};

fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;

    match TermpdfCommand::from_args()? {
        TermpdfCommand::View(options) => run_view(options),
        TermpdfCommand::Extract(options) => run_extract(options),
        TermpdfCommand::Grep(options) => run_grep(options),
        TermpdfCommand::Completions(shell) => {
            write_shell_completions(shell, &mut std::io::stdout().lock());
            Ok(())
        }
    }
}

fn run_view(options: PdfBackendOptions) -> color_eyre::Result<()> {
    let backend = PdfBackend::new(options.pdfium_lib_path.as_deref())?;
    let mut session = backend.open_session(&options.pdf_path)?;
    let document = session.document().clone();
    let mut app = App::with_path_and_source_sha256(
        document,
        session.pdf_path().to_path_buf(),
        session.source_sha256().to_string(),
    );
    if options.dark_mode {
        app.handle_key(KeyEvent::from(KeyCode::Char('i')));
    }
    // Terminals that leave TIOCGWINSZ pixel fields empty still answer escape queries.
    let _ = termpdf::term_pixels::prime_cell_pixels(Duration::from_millis(150));
    // Probe for Kitty graphics support before entering the alternate screen.
    // Explicit --force-kitty and --text-only modes do not need the probe and
    // must not leave graphics query responses available as keyboard input.
    let kitty_probe = if options.kitty_override.is_some() {
        None
    } else {
        termpdf::kitty::probe_kitty_graphics(Duration::from_millis(150))
    };
    let run_options = RunOptions::new(options.watch_mode)
        .with_kitty_override(options.kitty_override)
        .with_kitty_probe(kitty_probe)
        .with_control_socket(options.control_socket);
    ratatui::run(|terminal| run(terminal, &mut app, &backend, &mut session, run_options))?;

    Ok(())
}

fn run_extract(options: ExtractOptions) -> color_eyre::Result<()> {
    let backend = PdfBackend::new(options.pdfium_lib_path.as_deref())?;
    let session = backend.open_session(&options.pdf_path)?;
    let source = SourceMetadata {
        file_name: options
            .pdf_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        sha256: session.source_sha256().to_string(),
        size_bytes: session.source_size(),
    };
    let image_assets = session.extract_image_assets()?;
    let pack = LayoutPack::from_document_with_images(session.document(), source, image_assets);
    let result = pack.write_to_dir(
        &options.output_dir,
        LayoutWriteOptions::new(options.overwrite),
    )?;

    println!("Wrote layout pack to {}", result.output_dir.display());

    Ok(())
}

fn run_grep(options: GrepOptions) -> color_eyre::Result<()> {
    let matches = grep_layout_pack(
        &options.layout_dir,
        &options.pattern,
        LayoutGrepOptions::new(options.ignore_case, options.literal),
    )?;

    if options.json {
        serde_json::to_writer_pretty(std::io::stdout().lock(), &matches)?;
        println!();
        return Ok(());
    }

    for matched in matches {
        if options.refs_only {
            println!("{}", matched.ref_id);
        } else {
            println!("{}\t{}", matched.ref_id, matched.text);
        }
    }

    Ok(())
}
