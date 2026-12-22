//! Adds the first symbol of one `.kicad_sym` library to another, in step with a running KiCad.
//!
//! ```sh
//! cargo run --features ipc --example add_symbol -- from.kicad_sym to.kicad_sym [project directory]
//! ```
//!
//! With a project directory the library is also listed in the project's table.

use std::error::Error;
use std::path::Path;

use kicad_tools::ipc;
use kicad_tools::library::{LibraryKind, TableRow, put_symbol_with_report, put_table_row};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [from, to, rest @ ..] = args.as_slice() else {
        return Err("usage: add_symbol from.kicad_sym to.kicad_sym [project directory]".into());
    };
    let source = kicad_tools::read_symbol_library(from, &std::fs::read_to_string(from)?)?;
    let symbol = source.symbols.first().ok_or("the library is empty")?;
    let to = Path::new(to);
    let kind = LibraryKind::Symbol;
    let mut kicad = ipc::prepare(to, kind)?;
    let old = to.exists().then(|| std::fs::read_to_string(to));
    let new = put_symbol_with_report(old.transpose()?.as_deref(), symbol, true)?;
    std::fs::write(to, new.text)?;
    for item in new.left_out {
        println!("left out: {item}");
    }
    if let [project] = rest {
        let project = Path::new(project);
        let file = to.file_name().ok_or("no file name")?.to_string_lossy();
        let row = TableRow {
            name: to
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            uri: format!("${{KIPRJMOD}}/{file}"),
        };
        let table = project.join(kind.table_name());
        let old = table.exists().then(|| std::fs::read_to_string(&table));
        if let Some(new) = put_table_row(old.transpose()?.as_deref(), kind, &row)? {
            std::fs::write(table, new)?;
        }
    }
    kicad.reload()?;
    let state = match (kicad.kicad_is_open(), kicad.kicad_lists_it()) {
        (false, _) => "is not running",
        (true, true) => "is loading the library again",
        (true, false) => "does not list the library; open the project again to see it",
    };
    println!("added {}; KiCad {state}", symbol.lib_id);
    Ok(())
}
