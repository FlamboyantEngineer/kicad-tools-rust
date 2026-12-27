//! What an item has and its text does not hold.

use std::collections::HashMap;

use ecad_model::{Diagnostic, Severity};

/// What kind of thing is lost, which decides the code and the severity of its diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The height of a component, which hardly any file holds.
    Height,
    /// Colors, fonts, line ends: nothing that connects or makes anything.
    Look,
    /// A margin of zero that overrides the board's setting.
    ZeroMargin,
    /// Copper, holes and nets.
    Copper,
    /// A 3D model.
    Model,
    /// A part of the name of the item.
    Name,
    /// The number of a pin, which became that of its pad.
    PinNumber,
    /// A reference or value that is only a placeholder.
    Placeholder,
    /// All else.
    Other,
}

impl Kind {
    fn code(self) -> &'static str {
        match self {
            Self::Height => "kicad.lib.height-not-written",
            Self::Look => "kicad.lib.look-not-written",
            Self::ZeroMargin => "kicad.lib.zero-margin-not-written",
            Self::Copper => "kicad.lib.copper-not-written",
            Self::Model => "kicad.lib.model-not-written",
            Self::Name => "kicad.lib.name-changed",
            Self::PinNumber => "kicad.lib.pin-number-changed",
            Self::Placeholder => "kicad.lib.placeholder-replaced",
            Self::Other => "kicad.lib.not-written",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::Height | Self::Look | Self::ZeroMargin | Self::PinNumber | Self::Placeholder => {
                Severity::Info
            }
            Self::Copper | Self::Model | Self::Name | Self::Other => Severity::Warning,
        }
    }
}

#[derive(Debug, Clone)]
struct Loss {
    kind: Kind,
    /// The words with `{}` or `{:?}` for the item. Two losses of the same words are alike.
    pattern: &'static str,
    what: String,
    item: Option<String>,
    layer: Option<String>,
    count: Option<usize>,
}

/// A list of losses. The words of each complete "the file does not hold …".
#[derive(Debug, Clone, Default)]
pub(crate) struct Losses(Vec<Loss>);

fn filled(pattern: &str, item: &str) -> String {
    if let Some((before, after)) = pattern.split_once("{:?}") {
        format!("{before}{item:?}{after}")
    } else if let Some((before, after)) = pattern.split_once("{}") {
        format!("{before}{item}{after}")
    } else {
        pattern.to_owned()
    }
}

impl Losses {
    fn push(&mut self, kind: Kind, pattern: &'static str, item: &str) -> &mut Loss {
        self.0.push(Loss {
            kind,
            pattern,
            what: filled(pattern, item),
            item: None,
            layer: None,
            count: None,
        });
        let last = self.0.len() - 1;
        &mut self.0[last]
    }

    pub fn add(&mut self, kind: Kind, what: &'static str) {
        self.push(kind, what, "");
    }

    /// One that belongs to `item`, such as a pin or a text.
    pub fn about(&mut self, kind: Kind, pattern: &'static str, item: &str) {
        self.push(kind, pattern, item).item = Some(item.to_owned());
    }

    pub fn on_layer(&mut self, kind: Kind, pattern: &'static str, layer: &str) {
        self.push(kind, pattern, layer).layer = Some(layer.to_owned());
    }

    /// `count` things at once, if there are any.
    pub fn count(&mut self, kind: Kind, pattern: &'static str, count: usize) {
        if count > 0 {
            self.push(kind, pattern, &count.to_string()).count = Some(count);
        }
    }

    pub fn append(&mut self, mut other: Self) {
        self.0.append(&mut other.0);
    }

    /// What the first of these is that `before` does not have. One about another pad, text or count
    /// is the same.
    pub fn new_since(&self, before: &Self) -> Option<&str> {
        let same = |a: &Loss, b: &Loss| a.pattern == b.pattern && a.layer == b.layer;
        let mut known: Vec<&Loss> = before.0.iter().collect();
        for loss in &self.0 {
            let Some(i) = known.iter().position(|k| same(k, loss)) else {
                return Some(&loss.what);
            };
            known.swap_remove(i);
        }
        None
    }

    /// One diagnostic for each, with the number of times where the same was lost more than once.
    pub fn into_diagnostics(self) -> Vec<Diagnostic> {
        let mut out: Vec<(Loss, usize)> = Vec::new();
        let mut known: HashMap<String, usize> = HashMap::new();
        for loss in self.0 {
            if let Some((_, times)) = known.get(&loss.what).and_then(|i| out.get_mut(*i)) {
                *times += 1;
            } else {
                known.insert(loss.what.clone(), out.len());
                out.push((loss, 1));
            }
        }
        let diagnostic = |(loss, times): (Loss, usize)| {
            let message = format!("The file does not hold {}.", loss.what);
            let code = loss.kind.code();
            let mut out = match loss.kind.severity() {
                Severity::Info => Diagnostic::info(code, message),
                Severity::Warning => Diagnostic::warning(code, message),
                Severity::Error => Diagnostic::error(code, message),
            };
            out.items.extend(loss.item);
            out.layer = loss.layer;
            let count = loss.count.or((times > 1).then_some(times));
            out.count = count.map(|n| u32::try_from(n).unwrap_or(u32::MAX));
            out
        };
        out.into_iter().map(diagnostic).collect()
    }
}
