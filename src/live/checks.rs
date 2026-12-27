//! KiCad's design rule and electrical rule checks on an open document with its unsaved changes.

use ecad_model::{Diagnostic, Point, Severity};

use super::proto::Message;
use super::{ApiError, Board, Schematic, geometry};

/// One finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// What was found, as the readers of this library tell theirs. The code is KiCad's own, such as `clearance`,
    /// `unconnected_items` or `pin_not_connected`. The message is KiCad's text, or the code in words when KiCad
    /// gives none. The items are KiCad's ids, and the place is a point of the model: nanometres with Y up.
    pub diagnostic: Diagnostic,
    /// The sheet's path, `/a/b`, in a schematic.
    pub sheet: String,
}

/// The result of a check.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Check {
    /// The findings the user did not exclude.
    pub findings: Vec<Finding>,
    /// How many findings the user excluded.
    pub excluded: usize,
}

impl Check {
    /// How many findings are errors.
    pub fn errors(&self) -> usize {
        let errors = self
            .findings
            .iter()
            .filter(|f| f.diagnostic.severity == Severity::Error);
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
        let text = marker.text("description");
        let message = if text.is_empty() {
            code.replace('_', " ")
        } else {
            text.to_owned()
        };
        let mut diagnostic = match marker.enumeration("severity").as_str() {
            "RS_ERROR" => Diagnostic::error(code, message),
            "RS_WARNING" => Diagnostic::warning(code, message),
            _ => Diagnostic::info(code, message),
        };
        let items = marker.messages("items").map(|i| i.text("value"));
        diagnostic.items = items.map(str::to_owned).collect();
        diagnostic.at = marker.message("position").map(|place| {
            let [x, y] = geometry::point(place);
            Point::new(x, y.saturating_neg())
        });
        let sheet = ["sheet_specific_path", "main_item_sheet_path"]
            .into_iter()
            .filter(|f| marker.has_field(f))
            .find_map(|f| marker.message(f));
        let sheet = sheet.map(super::schematic::path_text).unwrap_or_default();
        out.findings.push(Finding { diagnostic, sheet });
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// KT-LIVE-6.3
    #[test]
    fn reads_markers() {
        let reply = json!({"violations": [
            {"errorType": "DRCET_CLEARANCE", "severity": "RS_ERROR", "position": {"xNm": "10000000", "yNm": "20000000"},
             "items": [{"value": "a"}]},
            {"errorType": "DRCET_CLEARANCE", "excluded": true}]});
        let reply = Message::from_json("board.tasks.DrcTaskResult", &reply).unwrap();
        let check = from_markers(&reply, "DRCET_");
        assert_eq!((check.findings.len(), check.excluded), (1, 1));
        assert_eq!(check.findings[0].diagnostic.message, "clearance");
        assert_eq!(check.findings[0].diagnostic.items, ["a"]);
        assert_eq!(check.errors(), 1);
        // Where the board's reader puts an item that is at (10, 20) in KiCad.
        let at = check.findings[0].diagnostic.at;
        assert_eq!(at, Some(Point::from_mm(10.0, -20.0)));
    }
}
