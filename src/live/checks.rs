//! KiCad's design rule and electrical rule checks on an open document with its unsaved changes.

use super::proto::Message;
use super::{ApiError, Board, Schematic, to_mm};

/// How bad a [`Diagnostic`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Everything KiCad does not call a warning or an error.
    Info,
    /// A warning.
    Warning,
    /// An error.
    Error,
}

/// One finding.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    /// KiCad's code: `clearance`, `unconnected_items`, `pin_not_connected`.
    pub code: String,
    /// How bad it is.
    pub severity: Severity,
    /// KiCad's text; the code in words when KiCad gives none.
    pub message: String,
    /// The items it is about.
    pub items: Vec<String>,
    /// Where it is, in millimetres.
    pub at: Option<[f64; 2]>,
    /// The sheet's path, `/a/b`, in a schematic.
    pub sheet: String,
}

/// The result of a check.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Check {
    /// The findings the user did not exclude.
    pub findings: Vec<Diagnostic>,
    /// How many findings the user excluded.
    pub excluded: usize,
}

impl Check {
    /// How many findings are errors.
    pub fn errors(&self) -> usize {
        let errors = self
            .findings
            .iter()
            .filter(|d| d.severity == Severity::Error);
        errors.count()
    }
}

impl Board {
    /// Runs the design rule check. The zones are checked as they are filled now; see
    /// [`Board::refill_zones`].
    ///
    /// # Errors
    /// When KiCad cannot check it.
    pub fn check(&self) -> Result<Check, ApiError> {
        let start = Message::new("board.tasks.StartDrcTask");
        let token = self.task(start)?;
        let ask = Message::new("board.tasks.GetDrcTaskResult").with("token", token);
        let reply = self.client().call_long_for(&ask, MARKERS)?;
        Ok(from_markers(&reply, "DRCET_"))
    }
}

impl Schematic {
    /// Runs the electrical rule check on all sheets.
    ///
    /// # Errors
    /// When KiCad cannot check it.
    pub fn check(&self) -> Result<Check, ApiError> {
        let start = Message::new("schematic.tasks.StartErcTask");
        let token = self.task(start)?;
        let ask = Message::new("schematic.tasks.GetErcTaskResult").with("token", token);
        let reply = self.client().call_long_for(&ask, MARKERS)?;
        Ok(from_markers(&reply, "ERCET_"))
    }
}

/// What [`from_markers`] reads.
const MARKERS: &[&str] = &[
    "excluded_count",
    "violations.excluded",
    "violations.error_type",
    "violations.severity",
    "violations.description",
    "violations.items.value",
    "violations.position.x_nm",
];

/// Reads the answer of a check KiCad ran itself.
fn from_markers(reply: &Message, prefix: &str) -> Check {
    let mut out = Check {
        excluded: usize::try_from(reply.int("excluded_count")).unwrap_or_default(),
        ..Check::default()
    };
    for marker in reply.messages("violations") {
        if marker.flag("excluded") {
            out.excluded += 1;
            continue;
        }
        let code = marker.enumeration("error_type");
        let code = code.strip_prefix(prefix).unwrap_or(&code).to_lowercase();
        let severity = match marker.enumeration("severity").as_str() {
            "RS_ERROR" => Severity::Error,
            "RS_WARNING" => Severity::Warning,
            _ => Severity::Info,
        };
        let text = marker.text("description");
        let sheet = ["sheet_specific_path", "main_item_sheet_path"]
            .into_iter()
            .filter(|f| marker.has_field(f))
            .find_map(|f| marker.message(f));
        let sheet = sheet.map(super::schematic::path_text).unwrap_or_default();
        out.findings.push(Diagnostic {
            message: if text.is_empty() {
                code.replace('_', " ")
            } else {
                text.to_owned()
            },
            code,
            severity,
            items: marker
                .messages("items")
                .map(|i| i.text("value").to_owned())
                .collect(),
            at: marker
                .message("position")
                .map(|p| [to_mm(p.int("x_nm")), to_mm(p.int("y_nm"))]),
            sheet,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_markers() {
        let reply = json!({"violations": [
            {"errorType": "DRCET_CLEARANCE", "severity": "RS_ERROR", "position": {"xNm": "1500000"},
             "items": [{"value": "a"}]},
            {"errorType": "DRCET_CLEARANCE", "excluded": true}]});
        let reply = Message::from_json("board.tasks.DrcTaskResult", &reply).unwrap();
        let check = from_markers(&reply, "DRCET_");
        assert_eq!((check.findings.len(), check.excluded), (1, 1));
        assert_eq!(check.findings[0].message, "clearance");
        assert_eq!(check.findings[0].at, Some([1.5, 0.0]));
    }
}
