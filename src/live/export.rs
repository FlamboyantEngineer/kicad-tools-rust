//! KiCad's exports with options that give a usable file, and what it takes to export a design as it is
//! now.
//!
//! ```no_run
//! use std::path::Path;
//! use kicad_tools::live::{Server, export::Kind, find_cli};
//!
//! let kicad = Server::start(&find_cli().unwrap(), Some(Path::new("/work/board.kicad_pcb")))?;
//! let board = kicad.client().board()?;
//! board.refill_zones(&[])?;
//! // The options are the job's; any of them can be another.
//! let job = Kind::Position.job().with("side", "PS_FRONT");
//! board.export_current(job, Path::new("/out/front.csv"))?;
//! # Ok::<(), kicad_tools::live::ApiError>(())
//! ```

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value as Json, json};

use super::proto::Message;
use super::schematic::plain;
use super::{ApiError, Client, Document, DocumentKind, JobReport, Schematic, Server, find_cli};
use crate::sch::sheet_names;
use crate::write::quote;

/// An export of KiCad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Kind {
    /// Gerber files and the job file, with the layers and options the board is set to plot. Makes a folder.
    Gerbers,
    /// Excellon drill files. Makes a folder.
    Drill,
    /// The places of the parts, as CSV.
    Position,
    /// IPC-2581, version C.
    Ipc2581,
    /// ODB++ in a ZIP file.
    Odb,
    /// The IPC-D-356 netlist for electrical tests.
    IpcD356,
    /// The board with its parts as STEP.
    Step,
    /// The board with its parts as binary glTF.
    Glb,
    /// The board's statistics, as JSON.
    Stats,
    /// Layers of the board in one PDF: front copper and silkscreen and the outline.
    BoardPdf,
    /// The same layers in one SVG.
    BoardSvg,
    /// A lit 3D view of the board, as PNG.
    Render,
    /// Every sheet in one PDF.
    SchematicPdf,
    /// An SVG of every sheet. Makes a folder.
    SchematicSvg,
    /// The bill of materials as CSV, one row for equal parts.
    Bom,
    /// The netlist in KiCad's own format.
    Netlist,
    /// The netlist for SPICE.
    Spice,
}

impl Kind {
    /// Every export.
    pub const ALL: [Self; 17] = [
        Self::Gerbers,
        Self::Drill,
        Self::Position,
        Self::Ipc2581,
        Self::Odb,
        Self::IpcD356,
        Self::Step,
        Self::Glb,
        Self::Stats,
        Self::BoardPdf,
        Self::BoardSvg,
        Self::Render,
        Self::SchematicPdf,
        Self::SchematicSvg,
        Self::Bom,
        Self::Netlist,
        Self::Spice,
    ];

    /// Its short name, such as `gerbers` or `schematic_pdf`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Gerbers => "gerbers",
            Self::Drill => "drill",
            Self::Position => "position",
            Self::Ipc2581 => "ipc2581",
            Self::Odb => "odb",
            Self::IpcD356 => "ipcd356",
            Self::Step => "step",
            Self::Glb => "glb",
            Self::Stats => "stats",
            Self::BoardPdf => "pcb_pdf",
            Self::BoardSvg => "pcb_svg",
            Self::Render => "render",
            Self::SchematicPdf => "schematic_pdf",
            Self::SchematicSvg => "schematic_svg",
            Self::Bom => "bom",
            Self::Netlist => "netlist",
            Self::Spice => "spice",
        }
    }

    /// The export with this [`Kind::name`].
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// What it is an export of.
    pub fn document(self) -> DocumentKind {
        if self.preset().0.starts_with("board.") {
            DocumentKind::Board
        } else {
            DocumentKind::Schematic
        }
    }

    /// Whether it writes several files into a folder.
    pub fn is_folder(self) -> bool {
        matches!(self, Self::Gerbers | Self::Drill | Self::SchematicSvg)
    }

    /// The job for [`Document::export_current`] or [`Document::export`]. Lengths are millimetres. Its
    /// options are fields of KiCad's message and can be changed.
    ///
    /// # Panics
    /// Never: a test makes every job.
    pub fn job(self) -> Message {
        let (name, options) = self.preset();
        Message::from_json(name, &options).expect("the presets in this module fit KiCad's messages")
    }

    /// The message and its options.
    fn preset(self) -> (&'static str, Json) {
        let picture = json!({ "plotSettings": { "layers": ["BL_F_Cu", "BL_F_SilkS", "BL_Edge_Cuts"], "scale": 1.0, "drillMarks": "PDM_SMALL" },
        "pageMode": "BJPM_ALL_LAYERS_ONE_PAGE" });
        let model = |format: &str| {
            json!({ "format": format, "overwrite": true, "includeUnspecified": true,
            "exportBoardBody": true, "exportComponents": true, "substituteModels": true,
            "boardOutlinesChainingEpsilon": 0.01 })
        };
        // KiCad uses its message for places here too; the numbers are shares from 0 to 1. Without them
        // the picture is black.
        let light = |share: f64| json!({ "xNm": share, "yNm": share, "zNm": share });
        let pages = json!({ "plotSettings": { "plotAll": true, "plotDrawingSheet": true } });
        match self {
            Self::Gerbers => (
                "board.jobs.RunBoardJobExportGerbers",
                json!({ "useBoardPlotParams": true, "createGerberJobFile": true,
                "includeNetlistAttributes": true, "useX2Format": true, "precision": "GP_6" }),
            ),
            Self::Drill => (
                "board.jobs.RunBoardJobExportDrill",
                json!({ "format": "DF_EXCELLON", "units": "U_MM", "origin": "DO_ABSOLUTE",
                "zerosFormat": "DZF_DECIMAL" }),
            ),
            Self::Position => (
                "board.jobs.RunBoardJobExportPosition",
                json!({ "side": "PS_BOTH", "units": "U_MM", "format": "PF_CSV", "singleFile": true }),
            ),
            Self::Ipc2581 => (
                "board.jobs.RunBoardJobExportIpc2581",
                json!({ "units": "U_MM", "version": "IPC2581V_C", "precision": 6 }),
            ),
            Self::Odb => (
                "board.jobs.RunBoardJobExportODB",
                json!({ "units": "U_MM", "precision": 2, "compression": "ODBC_ZIP" }),
            ),
            Self::IpcD356 => ("board.jobs.RunBoardJobExportIpcD356", json!({})),
            Self::Step => ("board.jobs.RunBoardJobExport3D", model("B3D_STEP")),
            Self::Glb => ("board.jobs.RunBoardJobExport3D", model("B3D_GLB")),
            Self::Stats => (
                "board.jobs.RunBoardJobExportStats",
                json!({ "format": "SOF_JSON", "units": "U_MM" }),
            ),
            Self::BoardPdf => ("board.jobs.RunBoardJobExportPdf", picture),
            Self::BoardSvg => ("board.jobs.RunBoardJobExportSvg", picture),
            Self::Render => (
                "board.jobs.RunBoardJobExportRender",
                json!({ "format": "RF_PNG", "quality": "RQ_BASIC", "side": "RS_TOP", "width": 1600,
                "height": 900, "zoom": 1.0, "appearancePreset": "follow_plot_settings", "antiAlias": true,
                "lightTopIntensity": light(0.3), "lightBottomIntensity": light(0.1),
                "lightSideIntensity": light(0.2), "lightCameraIntensity": light(0.2),
                "lightSideElevation": 60 }),
            ),
            Self::SchematicPdf => ("schematic.jobs.RunSchematicJobExportPdf", pages),
            Self::SchematicSvg => ("schematic.jobs.RunSchematicJobExportSvg", pages),
            Self::Bom => (
                "schematic.jobs.RunSchematicJobExportBOM",
                json!({ "groupSymbols": true,
                "format": { "fieldDelimiter": ",", "stringDelimiter": "\"", "refDelimiter": "," },
                "fields": { "sortField": "Reference", "sortDirection": "BSD_ASCENDING", "fields": [
                    { "name": "Reference", "label": "Reference" },
                    { "name": "Value", "label": "Value", "groupBy": true },
                    { "name": "Footprint", "label": "Footprint", "groupBy": true },
                    { "name": "${QUANTITY}", "label": "Qty" },
                    { "name": "${DNP}", "label": "DNP", "groupBy": true },
                ] } }),
            ),
            Self::Netlist => (
                "schematic.jobs.RunSchematicJobExportNetlist",
                json!({ "format": "SNF_KICAD_SEXPR" }),
            ),
            Self::Spice => (
                "schematic.jobs.RunSchematicJobExportNetlist",
                json!({ "format": "SNF_SPICE" }),
            ),
        }
    }
}

impl Document {
    /// Exports the document as it is now, with its unsaved changes, also where [`Document::export`] would
    /// give an older state: for a KiCad without a window it writes a copy of the design to a temporary folder and
    /// exports that with a second one. That takes `kicad-cli` and the time to start it.
    ///
    /// # Errors
    /// As [`Document::export`], when the copy cannot be made, and when a changed sheet is a file outside the project.
    pub fn export_current(&self, job: Message, output: &Path) -> Result<JobReport, ApiError> {
        let copy = Copy::to_export(self)?;
        copy.as_ref()
            .map_or(self, |c| &c.document)
            .export(job, output)
    }
}

/// A folder that is gone with this value, unless it is kept.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Result<Self, ApiError> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("kicad-tools-{}-{count}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            match std::fs::create_dir(&folder) {
                Ok(()) => return Ok(Self(folder)),
                // An earlier program with the same number left a picture there.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(ApiError::io(&folder, &e)),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `text` with the project's folder in place of its variable.
pub(super) fn with_folder(text: &str, project: &Path) -> String {
    let project = project.to_string_lossy().replace('\\', "/");
    let project = quote(project.trim_end_matches('/'));
    text.replace("${KIPRJMOD}", &project[1..project.len() - 1])
}

/// `path` as it is named from `folder`. Both are named from the same place.
fn from_folder(path: &Path, folder: &Path) -> PathBuf {
    let shared = path.components().zip(folder.components());
    let shared = shared.take_while(|(a, b)| a == b).count();
    let up = folder
        .components()
        .skip(shared)
        .map(|_| Component::ParentDir);
    up.chain(path.components().skip(shared)).collect()
}

/// The text of a sheet for a copy of the design. A sheet below it that is in the copy is named from the
/// folder of `file`: by the project's folder it would be the saved one.
fn with_sheets(
    text: &str,
    file: &Path,
    project: &Path,
    files: &BTreeMap<PathBuf, String>,
) -> String {
    let folder = file.parent().unwrap_or(Path::new(""));
    let mut out = text.to_owned();
    // From the last to the first, so that the places before stay.
    for (range, name) in sheet_names(text).unwrap_or_default().into_iter().rev() {
        let name = name.replace('\\', "/");
        let inside = name
            .strip_prefix("${KIPRJMOD}")
            .map(|n| n.trim_start_matches('/'));
        let inside = inside.or_else(|| Path::new(&name).strip_prefix(project).ok()?.to_str());
        let Some(inside) = inside.map(|i| plain(Path::new(i))) else {
            continue;
        };
        if files.contains_key(&inside) {
            let name = from_folder(&inside, folder);
            out.replace_range(range, &quote(&name.to_string_lossy().replace('\\', "/")));
        }
    }
    out
}

/// A design in a temporary folder, open in a KiCad without a window that ends with this value.
pub(super) struct Copy {
    _server: Server,
    #[cfg_attr(
        not(feature = "live-tools"),
        expect(dead_code, reason = "it is kept to be removed at the end")
    )]
    pub(super) folder: Scratch,
    pub(super) document: Document,
}

impl Copy {
    /// Opens `file`, which is in `folder`.
    fn open(client: Option<&Client>, folder: Scratch, file: &Path) -> Result<Self, ApiError> {
        let given = client.and_then(|c| c.program("kicad-cli").ok());
        let cli = given.filter(|p| p.is_file()).or_else(find_cli);
        let cli = cli.ok_or_else(|| {
            ApiError::Invalid(
                "this needs the program kicad-cli of KiCad 11, which was not found".into(),
            )
        })?;
        let server = Server::start(&cli, Some(file))?;
        let board = file.extension().is_some_and(|e| e == "kicad_pcb");
        let document = if board {
            (*server.client().board()?).clone()
        } else {
            (*server.client().schematic()?).clone()
        };
        Ok(Self {
            _server: server,
            folder,
            document,
        })
    }

    /// A board of its own with this text.
    #[cfg(feature = "live-tools")]
    pub(super) fn board(client: Option<&Client>, text: &str) -> Result<Self, ApiError> {
        let folder = Scratch::new()?;
        let file = folder.0.join("copy.kicad_pcb");
        std::fs::write(&file, text).map_err(|e| ApiError::io(&file, &e))?;
        let project = file.with_extension("kicad_pro");
        std::fs::write(&project, "{}\n").map_err(|e| ApiError::io(&project, &e))?;
        Self::open(client, folder, &file)
    }

    /// A copy of an open design to export from, when it needs one: without a window, KiCad
    /// 11.0.0-rc1 exports the design as it was when it was opened.
    pub(super) fn to_export(document: &Document) -> Result<Option<Self>, ApiError> {
        // Only an editor has a selection.
        if !document.selection(&[]).is_err_and(|e| e.is_unsupported()) {
            return Ok(None);
        }
        let (project, name) = (document.folder(), document.project_name());
        let mut files = BTreeMap::new();
        let main = if document.spec().enumeration("type") == "DOCTYPE_PCB" {
            let main = PathBuf::from(format!("{name}.kicad_pcb"));
            files.insert(main.clone(), document.to_text()?);
            main
        } else {
            files = Schematic::new(document).files()?;
            PathBuf::from(format!("{name}.kicad_sch"))
        };
        for entry in project.read_dir().into_iter().flatten().flatten() {
            let file = PathBuf::from(entry.file_name());
            let ending = file.extension().and_then(|e| e.to_str());
            let table = ["sym-lib-table", "fp-lib-table"].map(Path::new);
            if ending == Some("kicad_wks")
                || file == Path::new(&format!("{name}.kicad_pro"))
                || table.contains(&file.as_path())
            {
                let from = entry.path();
                files.insert(
                    file,
                    std::fs::read_to_string(&from).map_err(|e| ApiError::io(&from, &e))?,
                );
            }
        }
        let folder = Scratch::new()?;
        let at = folder.0.join(inner_folder(files.keys()));
        for (name, text) in &files {
            if name.is_absolute() {
                // KiCad finds such a sheet where it is, as it was saved.
                if document.is_modified()? == Some(false) {
                    continue;
                }
                return Err(ApiError::Invalid(format!(
                    "{} is a sheet outside the project: save the schematic first",
                    name.display()
                )));
            }
            let file = at.join(name);
            let parent = file.parent().unwrap_or(&at);
            std::fs::create_dir_all(parent).map_err(|e| ApiError::io(parent, &e))?;
            let text = with_sheets(text, name, &project, &files);
            std::fs::write(&file, with_folder(&text, &project))
                .map_err(|e| ApiError::io(&file, &e))?;
        }
        Self::open(Some(document.client()), folder, &at.join(main)).map(Some)
    }
}

/// A folder deep enough that files named with `..` from it stay in the one it is in.
fn inner_folder<'a>(files: impl Iterator<Item = &'a PathBuf>) -> PathBuf {
    let up = |f: &PathBuf| {
        let parts = f.components();
        parts.filter(|c| *c == Component::ParentDir).count()
    };
    "p/".repeat(files.map(up).max().unwrap_or(0)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-LIVE-8.4
    #[test]
    fn every_export_has_a_name_and_a_job_for_its_document() {
        for kind in Kind::ALL {
            assert_eq!(Kind::from_name(kind.name()), Some(kind));
            let job = kind.job();
            assert!(job.has_field("job_settings"), "{kind:?}");
            let board = job.name().starts_with("board.");
            assert_eq!(kind.document() == DocumentKind::Board, board, "{kind:?}");
        }
        assert_eq!(Kind::from_name("gerber"), None);
        let layers = |kind: Kind| kind.job().to_json()["plotSettings"]["layers"].clone();
        let usual = json!(["BL_F_Cu", "BL_F_SilkS", "BL_Edge_Cuts"]);
        assert_eq!(layers(Kind::BoardSvg), usual);
        // Those the board is set to plot.
        assert_eq!(layers(Kind::Gerbers), Json::Null);
    }

    /// KT-TOOLS-5.3
    #[test]
    fn a_copy_names_its_own_sheets() {
        let files = ["a.kicad_sch", "sub/b.kicad_sch", "../c.kicad_sch"];
        let files = files.map(|f| (PathBuf::from(f), String::new())).into();
        let named = |name: &str, by: &str| {
            let text = format!(
                "(kicad_sch (sheet (at 1 1) (property \"Sheetfile\" \"{name}\" (at 0 0 0))))"
            );
            let text = with_sheets(&text, Path::new(by), Path::new("/work/p"), &files);
            sheet_names(&text).unwrap().remove(0).1
        };
        assert_eq!(
            named("${KIPRJMOD}/sub/b.kicad_sch", "a.kicad_sch"),
            "sub/b.kicad_sch"
        );
        assert_eq!(
            named("/work/p/sub/b.kicad_sch", "sub/x.kicad_sch"),
            "b.kicad_sch"
        );
        assert_eq!(
            named("${KIPRJMOD}/../c.kicad_sch", "sub/x.kicad_sch"),
            "../../c.kicad_sch"
        );
        for same in [
            "sub/b.kicad_sch",
            "/far/b.kicad_sch",
            "${KIPRJMOD}/none.kicad_sch",
        ] {
            assert_eq!(named(same, "a.kicad_sch"), same);
        }
    }

    #[test]
    fn a_copy_lies_deep_enough_for_the_files_above_it() {
        let of = |files: &[&str]| {
            let files: Vec<_> = files.iter().map(PathBuf::from).collect();
            inner_folder(files.iter())
        };
        assert_eq!(of(&["a.kicad_sch", "sub/b.kicad_sch"]), Path::new(""));
        assert_eq!(of(&["a", "../b", "../../c/d"]), Path::new("p/p"));
    }

    #[test]
    fn the_project_folder_fills_its_variable() {
        let text = with_folder(
            "(model \"${KIPRJMOD}/a.step\")",
            Path::new("C:\\my \"x\"\\"),
        );
        assert_eq!(text, "(model \"C:/my \\\"x\\\"/a.step\")");
    }
}
