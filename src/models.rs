//! Embedded 3D models as files of their own, for programs that cannot read them inside a design.
//!
//! KiCad 11.0.0-rc1 can fail to read a STEP model from inside a board (`Cannot identify actual file type`), and
//! many other programs read only files.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use ecad_model::board::{ModelFormat, ModelSource};

use crate::Error;
use crate::embedded::EMBEDDED;
pub use crate::embedded::ModelFiles;
use crate::sexpr::{root_keyword, root_lists};
use crate::write::quote;

/// An embedded model that [`unpack_models`] took out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpackedModel {
    /// The path that the design had, `kicad-embed://` and the name.
    pub uri: String,
    /// The path that the new text has.
    pub path: String,
    /// What the file at that path has to hold.
    pub data: Arc<[u8]>,
}

/// What [`unpack_models`] gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpacked {
    /// The board or footprint, with paths of files in place of embedded models.
    pub text: String,
    /// The files to write, each once.
    pub models: Vec<UnpackedModel>,
}

/// Points the visible 3D models that a `.kicad_pcb` or `.kicad_mod` file holds to files in `folder`, a path with
/// `/` or `\` that the caller chooses, and gives the files to write there. Names in the folder are
/// `model-0.step`, `model-1.wrl` and so on, so that no name of the design counts as a path. All else in the text
/// stays. A model that is hidden, missing or damaged keeps its path.
///
/// # Errors
/// When the text is not a board or a footprint file, or not well-formed.
pub fn unpack_models(text: &str, folder: &str) -> Result<Unpacked, Error> {
    let head = root_keyword(text);
    let design = if head == "kicad_pcb" {
        crate::read_board("", text)?
    } else {
        crate::read_footprints("", text)?
    };
    let boards = design.board.iter().chain(&design.footprints);
    let components = boards.flat_map(|b| &b.components);
    let has_embedded = |c: &ecad_model::board::Component| {
        c.models
            .iter()
            .any(|m| matches!(m.source, ModelSource::Embedded { .. }))
    };
    // No byte ranges are needed for designs whose links all stay as they are.
    if !components.clone().any(has_embedded) {
        return Ok(Unpacked {
            text: text.to_owned(),
            models: Vec::new(),
        });
    }
    let footprints: Vec<Range<usize>> = if matches!(head, "footprint" | "module") {
        std::iter::once(0..text.len()).collect()
    } else {
        let own = root_lists(text)?.lists.into_iter();
        let own = own.filter(|(_, n)| n.is("footprint") || (head == "kicad_pcb" && n.is("module")));
        own.map(|(range, _)| range).collect()
    };
    let folder = folder.replace('\\', "/");
    let folder = folder.trim_end_matches('/');
    let mut models: Vec<UnpackedModel> = Vec::new();
    // Local stores can assign the same name to different bytes.
    let mut by_name = HashMap::<&str, Vec<usize>>::new();
    // Copy in file order so each new path doesn't shift the whole embedded store.
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (footprint, component) in footprints.into_iter().zip(components) {
        if !has_embedded(component) {
            continue;
        }
        let Some(own) = text.get(footprint.clone()) else {
            continue;
        };
        // Models with a path enter the component in file order. A hidden reference
        // can have the same name as a visible one and must stay embedded.
        let nodes = root_lists(own)?
            .lists
            .into_iter()
            .filter(|(_, node)| node.is("model") && node.arg_str(0).is_some());
        for ((range, node), model) in nodes.zip(&component.models) {
            let ModelSource::Embedded { name, data } = &model.source else {
                continue;
            };
            let Some(uri) = node.arg_str(0).filter(|u| u.starts_with(EMBEDDED)) else {
                continue;
            };
            let candidates = by_name.entry(name).or_default();
            let known = candidates.iter().copied().find(|&i| {
                let other = &models[i].data;
                Arc::ptr_eq(other, data) || other == data
            });
            let index = known.unwrap_or_else(|| {
                // Only models of a known format are decoded. The full extension
                // also identifies a compressed file, e.g. model-0.stp.gz.
                let ending = ModelFormat::split_name(name)
                    .map(|(_, e)| e)
                    .filter(|e| e.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.'))
                    .unwrap_or_default();
                let index = models.len();
                models.push(UnpackedModel {
                    uri: uri.to_owned(),
                    path: format!("{folder}/model-{index}.{ending}"),
                    data: data.clone(),
                });
                candidates.push(index);
                index
            });
            let model = own.get(range.clone()).unwrap_or_default();
            if let Some((place, _)) = root_lists(model)?.atoms.get(1) {
                let start = footprint.start + range.start;
                out.push_str(&text[copied..start + place.start]);
                out.push_str(&quote(&models[index].path));
                copied = start + place.end;
            }
        }
    }
    out.push_str(&text[copied..]);
    Ok(Unpacked { text: out, models })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One uncompressed block with the first and the last line of a STEP file.
    const STEP: &str = "|KLUv/SAf+QAASVNPLTEwMzAzLTIxOwpFTkQtSVNPLTEwMzAzLTIxOw==|";

    fn footprint(model: &str) -> String {
        format!(
            "(footprint \"P:T\" (layer \"F.Cu\") (at 42 12 90)\n (model \"{model}\" (offset (xyz 1 2 3)) (scale (xyz 1 1 1)))\n)"
        )
    }

    fn store(name: &str) -> String {
        format!("(embedded_files (file (name \"{name}\") (type model) (data {STEP})))")
    }

    /// KT-EMBED-4.1
    #[test]
    fn embedded_models_become_files_and_all_else_stays() {
        let print = footprint("kicad-embed://my part.step");
        let text = format!(
            "(kicad_pcb (version 20241229)\n{print}\n{print}\n{}\n)\n",
            store("my part.step")
        );
        let out = unpack_models(&text, "C:\\tmp\\").unwrap();
        // Two parts with one model share its file.
        let [model] = &out.models[..] else {
            panic!("{:?}", out.models)
        };
        assert_eq!(model.uri, "kicad-embed://my part.step");
        assert_eq!(model.path, "C:/tmp/model-0.step");
        assert_eq!(&*model.data, b"ISO-10303-21;\nEND-ISO-10303-21;");
        assert_eq!(out.text, text.replace(&model.uri, &model.path));

        let own = print.replacen("(layer", &format!("{} (layer", store("my part.step")), 1);
        let own = unpack_models(&own, "/t").unwrap();
        assert!(own.text.contains("(model \"/t/model-0.step\""));
    }

    /// KT-EMBED-4.1
    #[test]
    fn unequal_paths_keep_intervening_model_text_and_the_store() {
        let text = format!(
            r#"(footprint "A"
            (model "kicad-embed://a.step")
            (model "other/µ.step")
            (model "kicad-embed://a much longer case.step")
            {} {})"#,
            store("a.step"),
            store("a much longer case.step")
        );
        let out = unpack_models(&text, "long/output/folder").unwrap();
        assert_eq!(out.models.len(), 2);
        assert_eq!(
            out.text,
            text.replace("kicad-embed://a.step", "long/output/folder/model-0.step")
                .replace(
                    "kicad-embed://a much longer case.step",
                    "long/output/folder/model-1.step"
                )
        );
    }

    /// KT-EMBED-4.1
    #[test]
    fn only_the_visible_reference_to_a_shared_model_changes() {
        let text = format!(
            r#"(footprint "A" (model (type extruded))
            (model "kicad-embed://case.step" (hide yes))
            (model "kicad-embed://case.step")
            {})"#,
            store("case.step")
        );
        let out = unpack_models(&text, "/t").unwrap();
        assert_eq!(out.models.len(), 1);
        assert_eq!(
            out.text,
            text.replace(r#""kicad-embed://case.step")"#, r#""/t/model-0.step")"#)
        );
    }

    /// KT-EMBED-4.1
    #[test]
    fn a_model_that_cannot_be_taken_out_keeps_its_path() {
        let board = |print: &str, store: &str| format!("(kicad_pcb {print} {store})");
        let embedded = footprint("kicad-embed://a.step");
        for text in [
            board(&embedded, ""),
            board(&embedded, &store("a.step").replace("KLUv", "AAAA")),
            board(&footprint("../a.step"), &store("a.step")),
        ] {
            let out = unpack_models(&text, "/t").unwrap();
            assert_eq!((out.text, out.models), (text, vec![]));
        }
        assert!(unpack_models("(kicad_sch)", "/t").is_err());
    }
}
