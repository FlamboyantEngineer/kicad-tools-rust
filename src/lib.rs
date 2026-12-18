//! Reads KiCad files into the format-neutral [`ecad_model`].
//!
//! - [`read_board`]: `.kicad_pcb` boards;
//! - [`read_footprint`]: `.kicad_mod` footprints, [`read_footprints`] for library files with
//!   several;
//! - [`read_schematic`]: `.kicad_sch` schematics, following hierarchical sheets;
//! - [`read_symbol_library`]: `.kicad_sym` symbol libraries.
//!
//! KiCad 6 and later files are supported, including KiCad 9 and 10 net and layer spellings;
//! KiCad 5 boards (`module`, numbered nets) are read on a best-effort basis.

pub mod common;
mod embedded;
mod json;
pub mod pcb;
mod rules;
pub mod sch;
pub mod sexpr;

use std::fmt;

pub use pcb::{read_board, read_footprint, read_footprints};
pub use sch::{read_schematic, read_schematic_sheet, read_schematic_with, read_symbol_library};

/// Why a file could not be read.
#[derive(Debug)]
pub enum Error {
    /// The text is not a well-formed S-expression.
    Syntax(sexpr::ParseError),
    /// The file is an S-expression but not the expected KiCad document.
    NotKicad {
        /// The expected root keyword.
        expected: &'static str,
        /// The root keyword found.
        found: String,
    },
    /// A file could not be loaded.
    Io(String, std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax(e) => e.fmt(f),
            Error::NotKicad { expected, found } => {
                write!(f, "expected a `{expected}` document, found `{found}`")
            }
            Error::Io(path, e) => write!(f, "cannot read {path}: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<sexpr::ParseError> for Error {
    fn from(e: sexpr::ParseError) -> Self {
        Error::Syntax(e)
    }
}

/// Reads any supported KiCad file, choosing the reader from the root keyword.
///
/// Schematic sheets referenced by a `.kicad_sch` are not followed; use [`read_schematic`] for
/// that.
///
/// # Errors
///
/// Fails when the text is not a KiCad board, footprint, schematic or symbol library.
pub fn read_any(file_name: &str, text: &str) -> Result<ecad_model::Design, Error> {
    // Leading `#` comment lines are not part of the document.
    let mut body = text.trim_start();
    while body.starts_with('#') {
        body = body
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .trim_start();
    }
    let head = body
        .trim_start_matches('(')
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .next()
        .unwrap_or("");
    match head {
        "kicad_pcb" => read_board(file_name, text),
        "footprint" | "module" => read_footprint(file_name, text),
        // A footprint library file may hold several footprints.
        "kicad_footprint_lib" => read_footprints(file_name, text),
        "kicad_sch" => {
            let root = sch::RootSheet {
                file: file_name.to_owned(),
                ..sch::RootSheet::default()
            };
            let project = sch::ProjectText::default();
            sch::read_hierarchy(file_name, &[root], &project, false, &mut |_| {
                Some(text.to_owned())
            })
        }
        "kicad_symbol_lib" => read_symbol_library(file_name, text),
        other => Err(Error::NotKicad {
            expected: "kicad_pcb",
            found: other.to_owned(),
        }),
    }
}

/// Reads a KiCad project: the schematic hierarchy and the board that share the project's name.
///
/// `path` may name the `.kicad_pro`, the root `.kicad_sch` or the `.kicad_pcb`. Either half may
/// be missing; a missing half is reported as a diagnostic. The schematic's roots are the
/// project file's top-level sheets (KiCad 10), else `<project>.kicad_sch`; the project's text
/// variables are expanded in sheet texts, title blocks and symbol fields while reading.
///
/// # Errors
///
/// Fails when neither a schematic nor a board can be read.
pub fn read_project(path: &std::path::Path) -> Result<ecad_model::Design, Error> {
    let dir = path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    read_project_with(&name, |rel| std::fs::read_to_string(dir.join(rel)).ok()).map_err(|e| match e
    {
        Error::Io(_, io) => Error::Io(path.display().to_string(), io),
        other => other,
    })
}

/// Reads a KiCad project from any file source, such as files held in memory on the web.
///
/// `name` is the file name of the `.kicad_pro`, root `.kicad_sch` or `.kicad_pcb`. `load`
/// receives paths relative to the project's folder (the project files and child sheets) and
/// returns their text, or `None` when a file does not exist.
///
/// # Errors
///
/// Fails when neither a schematic nor a board can be read, or one is not a KiCad file.
pub fn read_project_with(
    name: &str,
    mut load: impl FnMut(&str) -> Option<String>,
) -> Result<ecad_model::Design, Error> {
    // A thin generic shell: the body is compiled once, not once per caller's loader.
    read_project_dyn(name, &mut load)
}

fn read_project_dyn(
    name: &str,
    load: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<ecad_model::Design, Error> {
    use ecad_model::{Design, Diagnostic, SourceFormat};
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let pcb_name = format!("{stem}.kicad_pcb");
    let mut design = Design::new(SourceFormat::KiCad, name);
    let project = load(&format!("{stem}.kicad_pro")).and_then(|text| {
        let parsed = json::Json::parse(&text);
        if parsed.is_none() {
            design.diagnostics.push(Diagnostic::warning(
                "kicad.project.invalid-project-file",
                format!("{stem}.kicad_pro is not valid JSON; its settings are ignored"),
            ));
        }
        parsed
    });
    // KiCad 10 projects may list several top-level sheets; older ones have one root named
    // after the project.
    let mut roots: Vec<sch::RootSheet> = project
        .as_ref()
        .and_then(|p| p.path(&["schematic", "top_level_sheets"]))
        .map(json::Json::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            Some(sch::RootSheet {
                file: entry.get("filename")?.as_str()?.to_owned(),
                uuid: entry
                    .get("uuid")
                    .and_then(json::Json::as_str)
                    .map(str::to_owned),
                name: entry
                    .get("name")
                    .and_then(json::Json::as_str)
                    .map(str::to_owned),
            })
        })
        .collect();
    if roots.is_empty() {
        roots.push(sch::RootSheet {
            file: format!("{stem}.kicad_sch"),
            ..sch::RootSheet::default()
        });
    }
    // Text variables are expanded while reading: the model has no place for them.
    let text = sch::ProjectText {
        name: Some(stem.rsplit(['/', '\\']).next().unwrap_or(stem).to_owned()),
        variables: project
            .as_ref()
            .and_then(|p| p.get("text_variables"))
            .map(json::Json::members)
            .unwrap_or_default()
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect(),
        // KiCad 10 project variants: `schematic.variants` = [{"name", "description"}].
        variants: project
            .as_ref()
            .and_then(|p| p.path(&["schematic", "variants"]))
            .map(json::Json::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|v| {
                let name = v.get("name")?.as_str()?.to_owned();
                let description = v
                    .get("description")
                    .and_then(json::Json::as_str)
                    .map(str::to_owned);
                Some((name, description))
            })
            .collect(),
    };
    let mut found = false;
    let project_text = text;
    match sch::read_hierarchy(name, &roots, &project_text, true, load) {
        Ok(sch) => {
            design.schematic = sch.schematic;
            design.variants = sch.variants;
            if let (Some(schematic), Some(ratio)) = (
                design.schematic.as_mut(),
                project
                    .as_ref()
                    .and_then(|p| p.path(&["schematic", "drawing", "text_offset_ratio"]))
                    .and_then(json::Json::as_f64),
            ) {
                for sheet in &mut schematic.sheets {
                    sheet.label_offset_ratio = Some(ratio);
                }
            }
            design.diagnostics.extend(sch.diagnostics);
            design.source.version = sch.source.version;
            design.source.generator = sch.source.generator;
            found = true;
        }
        Err(Error::Io(_, e)) if e.kind() == std::io::ErrorKind::NotFound => {
            design.diagnostics.push(Diagnostic::info(
                "kicad.project.no-schematic",
                "the project has no schematic",
            ));
        }
        Err(e) => return Err(e),
    }
    if let Some(text) = load(&pcb_name) {
        let pcb = pcb::read_board_with(&pcb_name, &text, &project_text)?;
        design.board = pcb.board;
        if let Some(board) = design.board.as_mut() {
            // Net classes and length rules live beside the board; power-net detection and
            // rule scopes need them, so the lengths are measured again.
            if let Some(project) = project.as_ref() {
                rules::apply_net_classes(board, project);
                board.diff_pairs = ecad_model::length::infer_diff_pairs(board);
            }
            if let Some(dru) = load(&format!("{stem}.kicad_dru")) {
                board.length_rules = rules::read_dru(&dru, board);
            }
            board.update_lengths();
        }
        design.diagnostics.extend(pcb.diagnostics);
        if let (Some(board), Some(project)) = (design.board.as_mut(), project.as_ref()) {
            apply_net_classes(board, project, &mut design.diagnostics);
        }
        if design.source.version.is_none() {
            design.source.version = pcb.source.version;
            design.source.generator = pcb.source.generator;
        }
        found = true;
    } else {
        design.diagnostics.push(Diagnostic::info(
            "kicad.project.no-board",
            "the project has no board",
        ));
    }
    if found {
        Ok(design)
    } else {
        Err(Error::Io(
            name.to_owned(),
            std::io::Error::from(std::io::ErrorKind::NotFound),
        ))
    }
}

/// Gives the board's nets the net classes of a KiCad 6+ project (`net_settings` in the
/// `.kicad_pro`), to nets the board did not already class: the KiCad 6 member lists of
/// `classes[].nets`, then `netclass_assignments` (net name to a class, or to a list of
/// classes of which the first is kept), then the first matching `netclass_patterns` entry.
/// Patterns match as KiCad's anchored wildcards (`*`, `?`); patterns meant as regular
/// expressions are not applied and get one diagnostic.
fn apply_net_classes(
    board: &mut ecad_model::board::Board,
    project: &json::Json,
    diagnostics: &mut Vec<ecad_model::Diagnostic>,
) {
    let Some(settings) = project.get("net_settings") else {
        return;
    };
    let mut by_name: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for class in settings
        .get("classes")
        .map_or(&[][..], json::Json::as_array)
    {
        let Some(name) = class.get("name").and_then(json::Json::as_str) else {
            continue;
        };
        for net in class.get("nets").map_or(&[][..], json::Json::as_array) {
            if let Some(net) = net.as_str() {
                by_name.entry(net).or_insert(name);
            }
        }
    }
    for (net, class) in settings
        .get("netclass_assignments")
        .map_or(&[][..], json::Json::members)
    {
        let class = class
            .as_str()
            .or_else(|| class.as_array().first().and_then(json::Json::as_str));
        if let Some(class) = class {
            by_name.insert(net.as_str(), class);
        }
    }
    let patterns: Vec<(&str, &str)> = settings
        .get("netclass_patterns")
        .map_or(&[][..], json::Json::as_array)
        .iter()
        .filter_map(|p| Some((p.get("pattern")?.as_str()?, p.get("netclass")?.as_str()?)))
        .collect();
    let mut regex_like = 0;
    for net in &mut board.nets {
        if net.class.is_some() {
            continue;
        }
        let class = by_name.get(net.name.as_str()).copied().or_else(|| {
            patterns
                .iter()
                .find(|(pattern, _)| wildcard_match(pattern, &net.name))
                .map(|&(_, class)| class)
        });
        net.class = class.map(str::to_owned);
    }
    for (pattern, _) in &patterns {
        if pattern.contains(['.', '[', '(', '|', '^', '$', '\\', '{'])
            && !board.nets.iter().any(|n| wildcard_match(pattern, &n.name))
        {
            regex_like += 1;
        }
    }
    if regex_like > 0 {
        diagnostics.push(ecad_model::Diagnostic::warning(
            "kicad.project.unsupported",
            format!(
                "{regex_like} net class pattern(s) look like regular expressions; only wildcard \
                 patterns are applied"
            ),
        ));
    }
}

/// Whether `text` matches `pattern` as a whole, where `*` stands for any run of characters and
/// `?` for any one character (KiCad's anchored wildcard match, case-sensitive).
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // Iterative matching with one backtrack point for the last `*`: linear in practice and
    // never exponential.
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::wildcard_match;

    #[test]
    fn wildcards_match_whole_names() {
        assert!(wildcard_match("GND", "GND"));
        assert!(!wildcard_match("GND", "AGND"));
        assert!(!wildcard_match("gnd", "GND"));
        assert!(wildcard_match("*GND", "AGND"));
        assert!(wildcard_match("/12V*", "/12Vext"));
        assert!(wildcard_match("D?", "D0"));
        assert!(!wildcard_match("D?", "D10"));
        assert!(wildcard_match("a*b*c", "aXbYbZc"));
        assert!(wildcard_match("*", ""));
        assert!(!wildcard_match("?", ""));
    }
}
