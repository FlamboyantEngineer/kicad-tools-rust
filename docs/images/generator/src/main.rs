//! Draws the pictures of the README from `docs/samples`. See `docs/images/README.md`.
//!
//! ```sh
//! python3 ../../../scripts/clean-build.py run --release --locked -- ../../.. ..
//! ```

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use ecad_model::layer::Side;
use ecad_model::schematic::{SchSymbol, Sheet};
use ecad_model::{Board, Layer};
use ecad_raster::{CaptureRequest, FrameSpec, ImageSpec, Others, capture};
use ecad_svg::{SheetTheme, render_sheet};
use kicad_tools::library::put_symbol;
use kicad_tools::write::{FootprintOptions, footprint};
use resvg::{tiny_skia, usvg};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [repository, out] = args.as_slice() else {
        return Err("usage: kicad-tools-pictures <repository> <output directory>".into());
    };
    let samples = Path::new(repository).join("docs/samples");
    let out = Path::new(out);
    std::fs::create_dir_all(out)?;

    let project = kicad_tools::read_project(&samples.join("sensor-module.kicad_pro"))?;
    for d in &project.diagnostics {
        println!("{}: {}", d.code, d.message);
    }
    let board = project.board.ok_or("no board")?;
    let sheet = &project.schematic.ok_or("no schematic")?.sheets[0];
    board_picture(&board, &[], 1500, &out.join("board.png"))?;
    board_picture(&board, &["+3V3"], 1500, &out.join("board-net.png"))?;
    svg_picture(
        &render_sheet(sheet, &SheetTheme::kicad()),
        1600,
        &out.join("schematic.png"),
    )?;

    // Both library parts are written by this library and read back.
    let text = std::fs::read_to_string(samples.join("parts.kicad_sym"))?;
    let read = kicad_tools::read_symbol_library("parts.kicad_sym", &text)?;
    let text = put_symbol(None, &read.symbols[0], false)?.text;
    let written = kicad_tools::read_symbol_library("written.kicad_sym", &text)?;
    symbol_picture(&written.symbols[0], &out.join("symbol.png"))?;

    let file = "QFN-16-1EP_3x3mm_P0.5mm.kicad_mod";
    let text = std::fs::read_to_string(samples.join("parts.pretty").join(file))?;
    let read = kicad_tools::read_footprint(file, &text)?;
    let text = footprint(&read.footprints[0], &FootprintOptions::default())?.text;
    let written = kicad_tools::read_footprint(file, &text)?;
    footprint_picture(&written.footprints[0], &out.join("footprint.png"))
}

/// The top of the board, with `nets` highlighted and the rest dimmed.
fn board_picture(board: &Board, nets: &[&str], width: u32, path: &Path) -> Result<()> {
    let nets: BTreeSet<usize> = nets.iter().filter_map(|n| board.net_by_name(n)).collect();
    save(
        board,
        None,
        width,
        ImageSpec {
            nets,
            others: Others::Dim,
            ..ImageSpec::default()
        },
        path,
    )
}

fn footprint_picture(board: &Board, path: &Path) -> Result<()> {
    let layers = vec![
        Layer::Courtyard(Side::Top),
        Layer::Fabrication(Side::Top),
        Layer::TOP_COPPER,
        Layer::SolderPaste(Side::Top),
        Layer::Silkscreen(Side::Top),
        Layer::Drill,
    ];
    let window = Some([-2.6, -2.4, 5.2, 6.0]);
    save(
        board,
        window,
        900,
        ImageSpec {
            layers: Some(layers),
            ..ImageSpec::default()
        },
        path,
    )
}

/// Draws `window` of the board, or all of it with a margin.
fn save(
    board: &Board,
    window: Option<[f32; 4]>,
    side: u32,
    image: ImageSpec,
    path: &Path,
) -> Result<()> {
    let request = CaptureRequest {
        frame: FrameSpec {
            window,
            margin_mm: 1.0,
            max_width: side,
            max_height: side,
            ..FrameSpec::default()
        },
        images: vec![image],
    };
    std::fs::write(path, capture(board, &request)?.images[0].to_png()?)?;
    Ok(())
}

/// The symbol alone on a sheet without paper.
fn symbol_picture(symbol: &SchSymbol, path: &Path) -> Result<()> {
    let sheet = Sheet {
        symbols: vec![symbol.clone()],
        ..Sheet::default()
    };
    svg_picture(&render_sheet(&sheet, &SheetTheme::kicad()), 1000, path)
}

fn svg_picture(svg: &str, width: u32, path: &Path) -> Result<()> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default())?;
    let scale = width as f32 / tree.size().width();
    let height = (tree.size().height() * scale).round() as u32;
    let mut image = tiny_skia::Pixmap::new(width, height).ok_or("no pixels")?;
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut image.as_mut());
    image.save_png(path)?;
    Ok(())
}
