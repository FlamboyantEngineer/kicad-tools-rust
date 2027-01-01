//! What KiCad keeps of its circuit simulator: the directives on the sheets, the settings in the project and the workbook with
//! the plotted signals (feature `simulation`).
//!
//! A `.kicad_pro` and a `.wbk` file are changed through their JSON, so that what this module does not know stays.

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
        let project = parse(text)?;
        let settings = project.pointer("/schematic/ngspice");
        let default = Self::default();
        let mode = settings.and_then(|s| s.get("model_mode")?.as_i64());
        let workbook = settings.and_then(|s| s.get("workbook_filename")?.as_str());
        Ok(Self {
            model_mode: mode.unwrap_or(default.model_mode),
            workbook: workbook.unwrap_or_default().to_owned(),
        })
    }

    /// The text of the project with these settings. A project that has them already stays byte for byte.
    ///
    /// # Errors
    /// For a text that is no project.
    pub fn in_project(&self, text: &str) -> Result<String, SimulationError> {
        if Self::of_project(text)? == *self {
            return Ok(text.to_owned());
        }
        let mut project = parse(text)?;
        let settings = object(object(&mut project, "schematic")?, "ngspice")?;
        for (key, value) in [
            ("model_mode", json!(self.model_mode)),
            ("workbook_filename", json!(self.workbook)),
        ] {
            if let Some(settings) = settings.as_object_mut() {
                settings.insert(key.to_owned(), value);
            }
        }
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
        let check_list = |owner: &Value, key: &str| {
            if owner.get(key).is_some_and(|v| !v.is_array()) {
                return Err(SimulationError::Damaged(format!("{key} is no array")));
            }
            Ok(())
        };
        check_list(&value, "tabs")?;
        check_list(&value, "user_defined_signals")?;
        let book = Self(value);
        for tab in book.list("tabs") {
            if !tab.is_object() {
                return Err(SimulationError::Damaged("a tab is no object".to_owned()));
            }
            check_list(tab, "commands")?;
            check_list(tab, "traces")?;
        }
        Ok(book)
    }

    /// The text of the file.
    pub fn text(&self) -> String {
        written(&self.0)
    }

    fn list(&self, key: &str) -> &[Value] {
        self.0
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    /// The analyses with their plots. The gain and the phase of one signal count as one.
    pub fn tabs(&self) -> Vec<WorkbookTab> {
        let text =
            |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
        let tabs = self.list("tabs").iter().map(|tab| {
            let commands = tab.get("commands").and_then(Value::as_array);
            let command = commands.and_then(|c| c.first()?.as_str()).unwrap_or("");
            let traces = tab.get("traces").and_then(Value::as_array);
            let mut signals: Vec<PlottedSignal> = Vec::new();
            for trace in traces.into_iter().flatten() {
                let signal = text(trace, "signal");
                if !signal.is_empty() && !signals.iter().any(|s| s.signal == signal) {
                    let color = color(&text(trace, "color"));
                    signals.push(PlottedSignal { signal, color });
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
        let at = self.list("tabs").iter().position(|t| {
            t.get("analysis")
                .and_then(Value::as_str)
                .is_some_and(|a| a.eq_ignore_ascii_case(&analysis))
        });
        let own = at.and_then(|i| self.list("tabs").get(i).cloned()).unwrap_or_else(|| {
            json!({
                "analysis": analysis,
                "commands": ["", ".kicad adjustpaths", ".save all", ".probe alli", ".probe allp"],
                "dottedSecondary": false,
                "margins": { "bottom": 45, "left": 70, "right": 70, "top": 30 },
                "measurements": [],
                "showGrid": true,
            })
        });
        let Value::Object(mut own) = own else {
            return;
        };
        let mut commands = own
            .get("commands")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(first) = commands.first_mut() {
            *first = json!(tab.command);
        } else {
            commands.push(json!(tab.command));
        }
        own.insert("commands".to_owned(), Value::Array(commands));
        let old = own
            .get("traces")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let traces = traces(&analysis, &tab.signals, &old);
        own.insert("traces".to_owned(), Value::Array(traces));
        self.define(&tab.signals);
        let tabs = self
            .0
            .as_object_mut()
            .map(|o| o.entry("tabs").or_insert_with(|| json!([])));
        let Some(tabs) = tabs.and_then(Value::as_array_mut) else {
            return;
        };
        match at.and_then(|i| tabs.get_mut(i)) {
            Some(place) => *place = Value::Object(own),
            None => tabs.push(Value::Object(own)),
        }
    }

    /// KiCad keeps expressions apart from the signals of the circuit.
    fn define(&mut self, signals: &[PlottedSignal]) {
        let mut all = self.list("user_defined_signals").to_vec();
        for signal in signals.iter().filter(|s| !is_plain(&s.signal)) {
            if !all.iter().any(|a| a.as_str() == Some(&signal.signal)) {
                all.push(json!(signal.signal));
            }
        }
        if let Some(own) = self.0.as_object_mut() {
            own.insert("user_defined_signals".to_owned(), Value::Array(all));
        }
    }

    /// Takes the analysis of this kind out, such as `TRAN`. `false` when there is none.
    pub fn remove(&mut self, analysis: &str) -> bool {
        let tabs = self.0.get_mut("tabs").and_then(Value::as_array_mut);
        let Some(tabs) = tabs else {
            return false;
        };
        let before = tabs.len();
        tabs.retain(|t| {
            let own = t.get("analysis").and_then(Value::as_str);
            !own.is_some_and(|a| a.eq_ignore_ascii_case(analysis))
        });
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

fn traces(analysis: &str, signals: &[PlottedSignal], old: &[Value]) -> Vec<Value> {
    let named = |signal: &str| {
        let signal = signal.to_owned();
        move |t: &&Value| t.get("signal").and_then(Value::as_str) == Some(&signal)
    };
    let mut out = Vec::new();
    for (i, signal) in signals.iter().enumerate() {
        let before: Vec<&Value> = old.iter().filter(named(&signal.signal)).collect();
        let [r, g, b] = signal.color.map_or_else(
            || COLORS.get(i % COLORS.len()).copied().unwrap_or([0; 3]),
            |c| [c.r, c.g, c.b],
        );
        let written = format!("rgb({r}, {g}, {b})");
        if !before.is_empty() {
            out.extend(before.into_iter().map(|t| {
                let mut trace = t.clone();
                if signal.color.is_some()
                    && let Some(own) = trace.as_object_mut()
                {
                    own.insert("color".to_owned(), json!(written));
                }
                trace
            }));
            continue;
        }
        let shows = match signal
            .signal
            .get(..2)
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("V(") => VOLTAGE,
            Some("I(") => CURRENT,
            Some("P(") => POWER,
            _ => 0,
        };
        let kinds: &[i64] = match analysis {
            "TRAN" => &[OVER_TIME],
            "AC" => &[OVER_FREQUENCY | GAIN, OVER_FREQUENCY | PHASE],
            _ => &[0],
        };
        for kind in kinds {
            out.push(json!({
                "color": written,
                "signal": signal.signal,
                "trace_type": shows | kind,
            }));
        }
    }
    out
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
    fn malformed_workbook_lists_cannot_be_overwritten_as_if_absent() {
        // KT-SIM-2.4
        for value in [
            json!({"version": 6, "tabs": {}}),
            json!({"version": 6, "tabs": [1]}),
            json!({"version": 6, "tabs": [{"commands": ".tran 1u 10m"}]}),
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
        assert!(matches!(
            Workbook::read("# old"),
            Err(SimulationError::Damaged(_))
        ));
        assert!(matches!(
            Workbook::read("{}"),
            Err(SimulationError::Damaged(_))
        ));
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
