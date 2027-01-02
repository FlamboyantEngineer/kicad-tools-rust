//! The SPICE model that the `Sim.*` fields of a symbol name.

use ecad_model::schematic::{SchSymbol, SimModel, SimNode, simulation_pairs as pairs};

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
    let field = |key: &str| symbol.properties.get(key).map_or("", String::as_str);
    let (kind, name) = (field("Sim.Device"), field("Sim.Name"));
    if kind.is_empty() && name.is_empty() {
        return None;
    }
    let nodes = pairs(field("Sim.Pins")).into_iter();
    Some(SimModel {
        name: name.to_owned(),
        kind: kind.to_owned(),
        nodes: nodes
            .map(|(pin, name)| SimNode {
                name,
                pin: Some(pin),
            })
            .collect(),
        params: pairs(field("Sim.Params")),
        file: field("Sim.Library").to_owned(),
        ..SimModel::default()
    })
}
