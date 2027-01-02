//! What KiCad keeps of its circuit simulator: the directives on the sheets, the settings in the project and the workbook with
//! the plotted signals (feature `simulation`).
//!
//! A `.kicad_pro` and a `.wbk` file are changed through their JSON, so that what this module does not know stays.

use std::collections::{HashMap, HashSet};

use ecad_model::geometry::Color;
use serde_json::{Map, Value, json};

/// Why a file of the simulator cannot be read or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SimulationError {
    /// It is not the JSON that KiCad writes; holds what is wrong.
    Damaged(String),
    /// The workbook is from a newer KiCad; holds its version.
    Newer(i64),
}

impl std::fmt::Display for SimulationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Damaged(why) => write!(f, "the file cannot be read: {why}"),
            Self::Newer(version) => write!(
                f,
                "the simulation workbook has the version {version}, and only versions up to {NEWEST} are known"
            ),
        }
    }
}

impl std::error::Error for SimulationError {}

/// The newest version of a workbook that is known.
const NEWEST: i64 = 6;

fn parse(text: &str) -> Result<Value, SimulationError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Value =
        serde_json::from_str(text).map_err(|e| SimulationError::Damaged(e.to_string()))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(SimulationError::Damaged("it is no JSON object".to_owned()))
    }
}

fn written(value: &Value) -> String {
    // KiCad indents by two spaces and ends with a line break, as this does.
    format!("{value:#}\n")
}

/// The simulator settings of a project, `schematic.ngspice` in its `.kicad_pro` file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SimulatorSettings {
    /// For which simulator the models are written: 0 by the user's ngspice, 1 ngspice, 2 `PSpice`, 3 `LTspice`, 4 `PSpice` and
    /// `LTspice`, 5 HSPICE.
    pub model_mode: i64,
    /// The workbook beside the project. Empty when nobody saved one.
    pub workbook: String,
}

impl Default for SimulatorSettings {
    /// What KiCad gives a new project.
    fn default() -> Self {
        Self {
            model_mode: 4,
            workbook: String::new(),
        }
    }
}

impl SimulatorSettings {
    /// Reads them from the text of a `.kicad_pro` file. What is not there is as in a new project.
    ///
    /// # Errors
    /// For a text that is no project.
    pub fn of_project(text: &str) -> Result<Self, SimulationError> {
        Ok(Self::from_project(&parse(text)?))
    }

    fn from_project(project: &Value) -> Self {
        let settings = project.pointer("/schematic/ngspice");
        let default = Self::default();
        let mode = settings.and_then(|s| s.get("model_mode")?.as_i64());
        let workbook = settings.and_then(|s| s.get("workbook_filename")?.as_str());
        Self {
            model_mode: mode.unwrap_or(default.model_mode),
            workbook: workbook.unwrap_or_default().to_owned(),
        }
    }

    /// The text of the project with these settings. A project that has them already stays byte for byte.
    ///
    /// # Errors
    /// For a text that is no project.
    pub fn in_project(&self, text: &str) -> Result<String, SimulationError> {
        let mut project = parse(text)?;
        if Self::from_project(&project) == *self {
            return Ok(text.to_owned());
        }
        let settings = object(object(&mut project, "schematic")?, "ngspice")?;
        settings["model_mode"] = json!(self.model_mode);
        settings["workbook_filename"] = json!(self.workbook);
        Ok(written(&project))
    }
}

/// The object under a key, which is made when it is missing.
fn object<'v>(value: &'v mut Value, key: &str) -> Result<&'v mut Value, SimulationError> {
    let inner = value
        .as_object_mut()
        .map(|o| o.entry(key).or_insert_with(|| Value::Object(Map::new())));
    inner
        .filter(|v| v.is_object())
        .ok_or_else(|| SimulationError::Damaged(format!("{key} is no object")))
}

/// A signal that is plotted.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlottedSignal {
    /// Its name, such as `V(/out)`, `I(R1)` or `P(Q1)`, or an expression that the user defined.
    pub signal: String,
    /// The colour of its curve.
    pub color: Option<Color>,
}

impl PlottedSignal {
    /// A signal with the next colour that KiCad would give it.
    pub fn new(signal: impl Into<String>) -> Self {
        Self {
            signal: signal.into(),
            color: None,
        }
    }
}

/// An analysis with its plot, a tab of KiCad's simulator.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorkbookTab {
    /// The line that asks for the analysis, such as `.tran 1u 10m`.
    pub command: String,
    /// The signals in its plot, each once.
    pub signals: Vec<PlottedSignal>,
}

impl WorkbookTab {
    /// An analysis without a plotted signal.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            signals: Vec::new(),
        }
    }

    /// The name that a workbook has for the analysis: `TRAN` for `.tran 1u 10m`.
    pub fn analysis(&self) -> String {
        analysis_of(&self.command)
    }
}

fn analysis_of(command: &str) -> String {
    let word = command.split_whitespace().next().unwrap_or_default();
    word.trim_start_matches('.').to_ascii_uppercase()
}

/// A simulation workbook, `.wbk`.
///
/// ```
/// use kicad_tools::simulation::{PlottedSignal, Workbook, WorkbookTab};
///
/// let mut workbook = Workbook::default();
/// let mut tab = WorkbookTab::new(".tran 1u 10m");
/// tab.signals.push(PlottedSignal::new("V(/out)"));
/// workbook.set(&tab);
/// let read = Workbook::read(&workbook.text())?;
/// assert_eq!(read.tabs()[0].signals[0].signal, "V(/out)");
/// # Ok::<(), kicad_tools::simulation::SimulationError>(())
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Workbook(Value);

impl Default for Workbook {
    fn default() -> Self {
        Self(json!({
            "last_sch_text_sim_command": "",
            "tabs": [],
            "user_defined_signals": [],
            "version": NEWEST,
        }))
    }
}

/// The colours that KiCad's simulator gives to curves, in its order.
const COLORS: [[u8; 3]; 8] = [
    [228, 26, 28],
    [55, 126, 184],
    [77, 175, 74],
    [152, 78, 163],
    [255, 127, 0],
    [166, 86, 40],
    [247, 129, 191],
    [102, 194, 165],
];

/// The bits of a trace's type: what it shows, and over what.
const VOLTAGE: i64 = 0x01;
const CURRENT: i64 = 0x02;
const GAIN: i64 = 0x04;
const PHASE: i64 = 0x08;
const POWER: i64 = 0x10;
const OVER_TIME: i64 = 0x100;
const OVER_FREQUENCY: i64 = 0x200;

fn color(text: &str) -> Option<Color> {
    let inner = text.trim().strip_prefix("rgb")?.trim_start_matches('a');
    let inner = inner.trim().strip_prefix('(')?.strip_suffix(')')?;
    let mut parts = inner.split(',').map(|p| p.trim().parse::<u8>());
    let mut next = || parts.next()?.ok();
    Some(Color {
        r: next()?,
        g: next()?,
        b: next()?,
        a: 255,
    })
}

fn check_list<'a>(owner: &'a Value, key: &str) -> Result<&'a [Value], SimulationError> {
    match owner.get(key) {
        Some(Value::Array(values)) => Ok(values),
        None => Ok(&[]),
        Some(_) => Err(SimulationError::Damaged(format!("{key} is no array"))),
    }
}

fn list_mut<'a>(owner: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    owner
        .as_object_mut()
        .expect("workbooks and tabs are objects")
        .entry(key)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .expect("Workbook::read checks the lists")
}

fn signal_name(trace: &Value) -> &str {
    trace
        .get("signal")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn is_analysis(tab: &Value, analysis: &str) -> bool {
    tab.get("analysis")
        .and_then(Value::as_str)
        .is_some_and(|name| name.eq_ignore_ascii_case(analysis))
}

impl Workbook {
    /// Reads the text of a `.wbk` file.
    ///
    /// # Errors
    /// For a text that is no workbook, or one of a newer KiCad.
    pub fn read(text: &str) -> Result<Self, SimulationError> {
        let value = parse(text)?;
        let version = value.get("version").and_then(Value::as_i64);
        let version = version.ok_or_else(|| {
            SimulationError::Damaged("it has no version, as workbooks before KiCad 7".to_owned())
        })?;
        if version > NEWEST {
            return Err(SimulationError::Newer(version));
        }
        // Missing lists can be created. Treating a malformed list as empty
        // would let an edit discard its contents or skip the requested plot.
        check_list(&value, "user_defined_signals")?;
        for tab in check_list(&value, "tabs")? {
            if !tab.is_object() {
                return Err(SimulationError::Damaged("a tab is no object".to_owned()));
            }
            if check_list(tab, "commands")?
                .first()
                .is_some_and(|v| !v.is_string())
            {
                return Err(SimulationError::Damaged(
                    "the analysis command is no string".to_owned(),
                ));
            }
            for trace in check_list(tab, "traces")? {
                if signal_name(trace).is_empty() {
                    return Err(SimulationError::Damaged(
                        "a trace has no signal name".to_owned(),
                    ));
                }
            }
        }
        Ok(Self(value))
    }

    /// The text of the file.
    pub fn text(&self) -> String {
        written(&self.0)
    }

    /// The analyses with their plots. The gain and the phase of one signal count as one.
    pub fn tabs(&self) -> Vec<WorkbookTab> {
        let tabs = self.0.get("tabs").and_then(Value::as_array);
        let tabs = tabs.into_iter().flatten().map(|tab| {
            let commands = tab.get("commands").and_then(Value::as_array);
            let command = commands.and_then(|c| c.first()?.as_str()).unwrap_or("");
            let traces = tab.get("traces").and_then(Value::as_array);
            let mut seen = HashSet::new();
            let mut signals = Vec::new();
            for trace in traces.into_iter().flatten() {
                let name = signal_name(trace);
                if !name.is_empty() && seen.insert(name) {
                    let color = trace.get("color").and_then(Value::as_str).and_then(color);
                    signals.push(PlottedSignal {
                        signal: name.to_owned(),
                        color,
                    });
                }
            }
            WorkbookTab {
                command: command.trim_end().to_owned(),
                signals,
            }
        });
        tabs.collect()
    }

    /// Gives the analysis of this kind these settings and plotted signals, or adds it. What else the tab holds, such as
    /// its measurements, stays, and so does a curve that is still plotted.
    pub fn set(&mut self, tab: &WorkbookTab) {
        let analysis = tab.analysis();
        let tabs = list_mut(&mut self.0, "tabs");
        let at = tabs
            .iter()
            .position(|t| is_analysis(t, &analysis))
            .unwrap_or_else(|| {
                tabs.push(json!({
                "analysis": analysis,
                "commands": ["", ".kicad adjustpaths", ".save all", ".probe alli", ".probe allp"],
                "dottedSecondary": false,
                "margins": { "bottom": 45, "left": 70, "right": 70, "top": 30 },
                "measurements": [],
                "showGrid": true,
            }));
                tabs.len() - 1
            });
        let own = &mut tabs[at];
        let commands = list_mut(own, "commands");
        if let Some(first) = commands.first_mut() {
            *first = json!(tab.command);
        } else {
            commands.push(json!(tab.command));
        }
        update_traces(&analysis, &tab.signals, list_mut(own, "traces"));
        self.define(&tab.signals);
    }

    /// KiCad keeps expressions apart from the signals of the circuit.
    fn define(&mut self, signals: &[PlottedSignal]) {
        let all = list_mut(&mut self.0, "user_defined_signals");
        let mut seen: HashSet<_> = all.iter().filter_map(Value::as_str).collect();
        let mut new = Vec::new();
        for signal in signals {
            if !signal.signal.is_empty()
                && !is_plain(&signal.signal)
                && seen.insert(signal.signal.as_str())
            {
                new.push(json!(signal.signal));
            }
        }
        all.extend(new);
    }

    /// Takes the analysis of this kind out, such as `TRAN`. `false` when there is none.
    pub fn remove(&mut self, analysis: &str) -> bool {
        let tabs = self.0.get_mut("tabs").and_then(Value::as_array_mut);
        let Some(tabs) = tabs else {
            return false;
        };
        let before = tabs.len();
        tabs.retain(|tab| !is_analysis(tab, analysis));
        tabs.len() != before
    }
}

/// Whether it is one signal, `V(/out)`, and no expression.
fn is_plain(signal: &str) -> bool {
    let inner = signal.strip_suffix(')').and_then(|s| s.split_once('('));
    inner.is_some_and(|(kind, name)| {
        kind.len() == 1 && kind.chars().all(|c| c.is_ascii_alphabetic()) && {
            // `V(a)+V(b)` ends with a bracket too. Names of nets can have brackets in pairs.
            let mut depth = 0_i32;
            name.chars().all(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth >= 0
            })
        }
    })
}

fn update_traces(analysis: &str, signals: &[PlottedSignal], curves: &mut Vec<Value>) {
    // Keep every curve of a requested signal together, including both halves of an AC plot.
    let mut by_name: HashMap<&str, Vec<Value>> = signals
        .iter()
        .filter(|s| !s.signal.is_empty())
        .map(|s| (s.signal.as_str(), Vec::new()))
        .collect();
    for trace in curves.drain(..) {
        if let Some(kept) = by_name.get_mut(signal_name(&trace)) {
            kept.push(trace);
        }
    }
    let kinds: &[i64] = match analysis {
        "TRAN" => &[OVER_TIME],
        "AC" => &[OVER_FREQUENCY | GAIN, OVER_FREQUENCY | PHASE],
        _ => &[0],
    };
    let mut colors = COLORS.into_iter().cycle();
    for signal in signals {
        let Some(mut before) = by_name.remove(signal.signal.as_str()) else {
            continue;
        };
        let next = colors.next().expect("the palette repeats");
        if !before.is_empty() && signal.color.is_none() {
            curves.extend(before);
            continue;
        }
        let [r, g, b] = signal.color.map_or(next, |c| [c.r, c.g, c.b]);
        let written = format!("rgb({r}, {g}, {b})");
        if !before.is_empty() {
            for trace in &mut before {
                trace["color"] = json!(written);
            }
            curves.extend(before);
            continue;
        }
        let shows = match signal.signal.as_bytes() {
            [b'V' | b'v', b'(', ..] => VOLTAGE,
            [b'I' | b'i', b'(', ..] => CURRENT,
            [b'P' | b'p', b'(', ..] => POWER,
            _ => 0,
        };
        for kind in kinds {
            curves.push(json!({
                "color": written,
                "signal": signal.signal,
                "trace_type": shows | kind,
            }));
        }
    }
}

/// The lines of SPICE in a text of a sheet, which KiCad puts into the netlist: an analysis such as `.tran 1u 10m`, or a directive
/// such as `.param R=1k`. They are all lines but comments when one of them starts with a dot and a letter, and none
/// otherwise.
///
/// ```
/// use kicad_tools::simulation::directives;
///
/// assert_eq!(directives("* slow\n.tran 1u 10m"), [".tran 1u 10m"]);
/// assert!(directives("See page 2.").is_empty());
/// ```
pub fn directives(text: &str) -> Vec<&str> {
    let starts = |l: &str| {
        let mut chars = l.chars();
        chars.next() == Some('.') && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
    };
    let lines = || text.lines().map(str::trim);
    if !lines().any(starts) {
        return Vec::new();
    }
    let used = lines().filter(|l| !l.is_empty() && !l.starts_with(['*', ';']));
    used.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_change_and_the_rest_of_the_project_stays() {
        // KT-SIM-1.1, KT-SIM-1.2
        let project =
            "{\n  \"board\": {\n    \"x\": 0.15\n  },\n  \"meta\": {\n    \"version\": 3\n  }\n}\n";
        assert_eq!(
            SimulatorSettings::of_project(project).unwrap(),
            SimulatorSettings::default()
        );
        assert_eq!(
            SimulatorSettings::default().in_project(project).unwrap(),
            project
        );
        let new = SimulatorSettings {
            model_mode: 2,
            workbook: "a.wbk".into(),
        };
        let text = new.in_project(project).unwrap();
        assert_eq!(SimulatorSettings::of_project(&text).unwrap(), new);
        assert!(text.contains("\"x\": 0.15") && text.ends_with("}\n"));
        assert!(SimulatorSettings::of_project("[]").is_err());
    }

    const SAVED: &str = r#"{"last_sch_text_sim_command":".tran 1u 10m","tabs":[{"analysis":"TRAN","commands":[".tran 1u 10m",
        ".save all"],"measurements":[{"expr":"RMS P(R1)","format":"3~W"}],"traces":[{"color":"rgb(1, 2, 3)","signal":"V(/a)",
        "trace_type":257,"own":1}]},{"analysis":"AC","commands":[".ac dec 10 1 1Meg\n"],"traces":[{"signal":"V(/a)","trace_type":517},
        {"signal":"V(/a)","trace_type":521}]}],"user_defined_signals":[],"version":6}"#;

    #[test]
    fn a_workbook_keeps_what_it_has_beside_the_plots() {
        // KT-SIM-2.1, KT-SIM-2.2, KT-SIM-2.3
        let mut book = Workbook::read(SAVED).unwrap();
        let tabs = book.tabs();
        assert_eq!(
            (tabs[1].command.as_str(), tabs[1].signals.len()),
            (".ac dec 10 1 1Meg", 1)
        );
        let mut tab = tabs[0].clone();
        assert_eq!(
            tab.signals[0].color,
            Some(Color {
                r: 1,
                g: 2,
                b: 3,
                a: 255
            })
        );
        tab.command = ".tran 1u 20m".into();
        tab.signals.push(PlottedSignal::new("V(/a)-V(/b)"));
        tab.signals.push(PlottedSignal::new("P(R1)"));
        book.set(&tab);
        let text = book.text();
        let now: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(now["tabs"][0]["measurements"][0]["expr"], "RMS P(R1)");
        assert_eq!(
            now["tabs"][0]["commands"],
            json!([".tran 1u 20m", ".save all"])
        );
        assert_eq!(now["tabs"][0]["traces"][0]["own"], 1);
        assert_eq!(now["tabs"][0]["traces"][2]["trace_type"], 272);
        assert_eq!(now["user_defined_signals"], json!(["V(/a)-V(/b)"]));
        // A new analysis plots the gain and the phase.
        assert!(book.remove("ac") && !book.remove("AC"));
        let mut ac = WorkbookTab::new(".ac dec 10 1 1k");
        ac.signals.push(PlottedSignal::new("V(Net-(D1-A))"));
        book.set(&ac);
        let now: Value = serde_json::from_str(&book.text()).unwrap();
        let types = |i: usize| now["tabs"][1]["traces"][i]["trace_type"].clone();
        assert_eq!((types(0), types(1)), (json!(517), json!(521)));
        assert_eq!(now["user_defined_signals"], json!(["V(/a)-V(/b)"]));
        assert_eq!(
            book.tabs()[1],
            WorkbookTab {
                signals: vec![PlottedSignal {
                    signal: "V(Net-(D1-A))".into(),
                    color: Some(Color {
                        r: 228,
                        g: 26,
                        b: 28,
                        a: 255
                    })
                }],
                ..ac
            }
        );
    }

    #[test]
    fn updating_an_analysis_matches_the_case_used_when_removing_it() {
        // KT-SIM-2.2
        let mut book = Workbook::read(&SAVED.replace("TRAN", "tran")).unwrap();
        book.set(&WorkbookTab::new(".tran 1u 20m"));
        assert_eq!(book.tabs().len(), 2);
        assert_eq!(book.tabs()[0].command, ".tran 1u 20m");
        assert!(book.remove("TRAN"));
        assert_eq!(book.tabs().len(), 1);
    }

    #[test]
    fn repeated_signals_do_not_multiply_curves_on_each_save() {
        // KT-SIM-2.1, KT-SIM-2.2, KT-SIM-2.3
        let mut book = Workbook::read(SAVED).unwrap();
        let mut tab = WorkbookTab::new(".ac dec 10 1 1Meg");
        tab.signals = ["V(/a)", "", "V(/a)", "V(a)-V(b)", "V(a)-V(b)"]
            .map(PlottedSignal::new)
            .into();
        book.set(&tab);
        let once = book.text();
        book.set(&tab);
        assert_eq!(book.text(), once);
        let saved = Workbook::read(&once).unwrap();
        let curves = saved.0["tabs"][1]["traces"].as_array().unwrap();
        assert_eq!(curves.len(), 4);
        assert_eq!(curves[0]["trace_type"], 517);
        assert_eq!(curves[1]["trace_type"], 521);
        assert_eq!(curves[2]["color"], "rgb(55, 126, 184)");
        assert_eq!(saved.0["user_defined_signals"], json!(["V(a)-V(b)"]));
    }

    #[test]
    fn malformed_workbook_lists_cannot_be_overwritten_as_if_absent() {
        // KT-SIM-2.4
        for value in [
            json!({"version": 6, "tabs": {}}),
            json!({"version": 6, "tabs": [1]}),
            json!({"version": 6, "tabs": [{"commands": ".tran 1u 10m"}]}),
            json!({"version": 6, "tabs": [{"commands": [{}]}]}),
            json!({"version": 6, "tabs": [{"traces": [null]}]}),
            json!({"version": 6, "tabs": [{"traces": [{"signal": 1}]}]}),
            json!({"version": 6, "tabs": [{"traces": {"signal": "V(a)"}}]}),
            json!({"version": 6, "user_defined_signals": "V(a)-V(b)"}),
        ] {
            assert!(matches!(
                Workbook::read(&value.to_string()),
                Err(SimulationError::Damaged(_))
            ));
        }
        let mut book = Workbook::read(r#"{"version":6}"#).unwrap();
        book.set(&WorkbookTab::new(".tran 1u 20m"));
        assert_eq!(book.tabs()[0].command, ".tran 1u 20m");
    }

    #[test]
    fn what_is_no_workbook_is_refused() {
        // KT-SIM-2.4
        for invalid in ["# old", "{}"] {
            assert!(matches!(
                Workbook::read(invalid),
                Err(SimulationError::Damaged(_))
            ));
        }
        assert_eq!(
            Workbook::read("{\"version\":7}"),
            Err(SimulationError::Newer(7))
        );
    }

    #[test]
    fn directives_are_texts_with_a_dot() {
        // KT-SIM-3.1
        assert!(directives("Note. Nothing").is_empty() && directives("... more").is_empty());
        assert_eq!(
            directives("*.ac dec 10 1 1Meg\n.tran 1u 10m\n"),
            [".tran 1u 10m"]
        );
        assert_eq!(
            directives(".model d1 d\n+ is=1e-14"),
            [".model d1 d", "+ is=1e-14"]
        );
    }
}
