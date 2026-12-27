//! The SPICE model that the `Sim.*` fields of a symbol name.

use ecad_model::schematic::{SchSymbol, SimModel, SimNode};

/// The SPICE model that the `Sim.*` fields of a symbol describe, as [`put_symbol`](crate::library::put_symbol)
/// writes them. `None` when there is no `Sim.Device` and no `Sim.Name`.
///
/// [`SimModel::file`] is the file as the symbol writes it. The caller reads it and fills in
/// [`SimModel::text`]. Nodes that go to no pin are not in the fields, and `Sim.Type` and other fields of KiCad's
/// own models have no place in the model, so the readers leave [`SchSymbol::simulation`] empty: a symbol that is
/// written again keeps its fields.
///
/// ```
/// let library = r#"(kicad_symbol_lib (symbol "Q" (property "Sim.Device" "NPN")
///     (property "Sim.Library" "q.lib") (property "Sim.Name" "BC847") (property "Sim.Pins" "1=C 2=B 3=E")))"#;
/// let symbol = kicad_tools::library::read_symbol(library, "Q")?.item;
/// let model = kicad_tools::library::simulation(&symbol).expect("a model");
/// assert_eq!((model.name.as_str(), model.kind.as_str()), ("BC847", "NPN"));
/// assert_eq!(model.nodes[2].pin.as_deref(), Some("3"));
/// # Ok::<(), kicad_tools::library::LibraryError>(())
/// ```
pub fn simulation(symbol: &SchSymbol) -> Option<SimModel> {
    let field = |key: &str| symbol.properties.get(key).cloned().unwrap_or_default();
    let (kind, name) = (field("Sim.Device"), field("Sim.Name"));
    if kind.is_empty() && name.is_empty() {
        return None;
    }
    let nodes = pairs(&field("Sim.Pins")).into_iter();
    Some(SimModel {
        name,
        kind,
        nodes: nodes
            .map(|(pin, name)| SimNode {
                name,
                pin: Some(pin),
            })
            .collect(),
        params: pairs(&field("Sim.Params")),
        file: field("Sim.Library"),
        ..SimModel::default()
    })
}

/// The `key=value` pairs of a field. Either side may be in quotes, with `\"` for a quote. A word without `=` is
/// no pair.
fn pairs(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    // The part before `=`, the one after it, and whether one was seen.
    let (mut key, mut value, mut has_value) = (String::new(), String::new(), false);
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let part = if has_value { &mut value } else { &mut key };
        match c {
            '\\' if quoted && chars.peek() == Some(&'"') => part.extend(chars.next()),
            '"' => quoted = !quoted,
            '=' if !quoted && !has_value => has_value = true,
            c if c.is_whitespace() && !quoted => {
                let pair = (std::mem::take(&mut key), std::mem::take(&mut value));
                if std::mem::take(&mut has_value) {
                    out.push(pair);
                }
            }
            c => part.push(c),
        }
    }
    if has_value {
        out.push((key, value));
    }
    out
}
