//! The settings of zones by the names that the tools give them, on KiCad's messages.

use serde_json::{Map, Value as Json, json};

use super::super::super::ops::items::{depth, known_net, net_of};
use super::super::super::proto::Message;
use super::super::super::{ApiError, item_id, nm, to_mm};
use super::super::items::layer_name;
use super::super::{Args, at, invalid, mm, vector_nm};
use super::hidden::Hidden;

/// The names of KiCad's values.
type Names = [(&'static str, &'static str)];

const KINDS: &Names = &[
    ("copper", "ZT_COPPER"),
    ("graphic", "ZT_GRAPHICAL"),
    ("rule_area", "ZT_RULE_AREA"),
    ("teardrop", "ZT_TEARDROP"),
];
const PADS: &Names = &[
    ("thermal", "ZCS_THERMAL"),
    ("solid", "ZCS_FULL"),
    ("none", "ZCS_NONE"),
    ("thermal_for_through_holes", "ZCS_PTH_THERMAL"),
];
const ISLANDS: &Names = &[
    ("remove", "IRM_ALWAYS"),
    ("keep", "IRM_NEVER"),
    ("remove_small", "IRM_AREA"),
];
const FILLS: &Names = &[
    ("solid", "ZFM_SOLID"),
    ("hatched", "ZFM_HATCHED"),
    ("thieving", "ZFM_COPPER_THIEVING"),
];
const SMOOTHING: &Names = &[
    ("none", "ZCSM_NONE"),
    ("chamfer", "ZCSM_CHAMFER"),
    ("fillet", "ZCSM_FILLET"),
];
const EDGES: &Names = &[
    ("min_width", "ZHFBM_USE_MIN_ZONE_THICKNESS"),
    ("hatch_width", "ZHFBM_USE_HATCH_THICKNESS"),
];
const PATTERNS: &Names = &[
    ("dots", "TP_DOTS"),
    ("squares", "TP_SQUARES"),
    ("crosshatch", "TP_CROSSHATCH"),
];
const BORDERS: &Names = &[
    ("line", "ZBS_SOLID"),
    ("edge", "ZBS_DIAGONAL_EDGE"),
    ("full", "ZBS_DIAGONAL_FULL"),
    ("invisible", "ZBS_INVISIBLE"),
];
const SOURCES: &Names = &[
    ("sheet", "PRST_SHEET_NAME"),
    ("component_class", "PRST_COMPONENT_CLASS"),
    ("group", "PRST_GROUP"),
    ("design_block", "PRST_DESIGN_BLOCK"),
];
const KEPT_OUT: [&str; 5] = ["copper", "tracks", "vias", "pads", "footprints"];

const NET: &str = "copper_settings.net";
const CLEARANCE: &str = "copper_settings.clearance.value_nm";
const MIN_WIDTH: &str = "copper_settings.min_thickness.value_nm";
const CONNECTION: &str = "copper_settings.connection.zone_connection";
const GAP: &str = "copper_settings.connection.thermal_spokes.gap.value_nm";
const SPOKE: &str = "copper_settings.connection.thermal_spokes.width.value_nm";
const ISLAND: &str = "copper_settings.island_mode";
const ISLAND_AREA: &str = "copper_settings.min_island_area";
const FILL: &str = "copper_settings.fill_mode";
const CORNERS: &str = "copper_settings.corner_smoothing";
const RADIUS: &str = "copper_settings.corner_radius.value_nm";
const HATCH_WIDTH: &str = "copper_settings.hatch_settings.thickness.value_nm";
const HATCH_GAP: &str = "copper_settings.hatch_settings.gap.value_nm";
const HATCH_ANGLE: &str = "copper_settings.hatch_settings.orientation.value_degrees";
const HATCH_SMOOTHING: &str = "copper_settings.hatch_settings.hatch_smoothing_ratio";
const HATCH_HOLE: &str = "copper_settings.hatch_settings.hatch_hole_min_area_ratio";
const HATCH_EDGE: &str = "copper_settings.hatch_settings.border_mode";
const PATTERN: &str = "copper_settings.thieving_settings.pattern";
const ELEMENT: &str = "copper_settings.thieving_settings.element_size.value_nm";
const ELEMENT_GAP: &str = "copper_settings.thieving_settings.gap.value_nm";
const LINE_WIDTH: &str = "copper_settings.thieving_settings.line_width.value_nm";
const STAGGER: &str = "copper_settings.thieving_settings.stagger";
const PATTERN_ANGLE: &str = "copper_settings.thieving_settings.orientation.value_degrees";
const BORDER: &str = "border.style";
const PITCH: &str = "border.pitch.value_nm";
const PLACEMENT: &str = "rule_area_settings.placement_enabled";
const SOURCE: &str = "rule_area_settings.placement_source_type";
const SOURCE_NAME: &str = "rule_area_settings.placement_source";

/// Square nanometres in a square millimetre.
const MM2: f64 = 1e12;

/// What only zones that are filled have.
const OF_FILLED: [&str; 14] = [
    "net",
    "priority",
    "clearance",
    "min_width",
    "pads",
    "thermal_gap",
    "spoke_width",
    "islands",
    "min_island_area",
    "fill",
    "hatch",
    "thieving",
    "corner_smoothing",
    "corner_radius",
];
/// What a zone on other layers than copper has no use for.
const OF_COPPER: [&str; 8] = [
    "net",
    "clearance",
    "pads",
    "thermal_gap",
    "spoke_width",
    "islands",
    "min_island_area",
    "thieving",
];
const OF_RULE_AREAS: [&str; 2] = ["keep_out", "placement"];

fn to_kicad(names: &'static Names, key: &str, name: &str) -> Result<&'static str, ApiError> {
    let found = names.iter().find(|(ours, _)| *ours == name);
    found
        .map(|(_, kicads)| *kicads)
        .ok_or_else(|| invalid(format!("{key} cannot be {name}")))
}

/// A value of KiCad by our name. One that has none keeps KiCad's.
fn to_ours(names: &'static Names, item: &Message, path: &str) -> Json {
    let value = item.enumeration(path);
    let found = names.iter().find(|(_, kicads)| *kicads == value);
    found.map_or_else(|| json!(value), |(ours, _)| json!(ours))
}

pub(super) fn is_rule_area(zone: &Message) -> bool {
    zone.enumeration("type") == "ZT_RULE_AREA"
}

pub(super) fn is_teardrop(zone: &Message) -> bool {
    zone.enumeration("type") == "ZT_TEARDROP"
}

/// Whether a zone takes part in the order in which zones are filled.
pub(super) fn is_filled_kind(zone: &Message) -> bool {
    !is_rule_area(zone) && !is_teardrop(zone)
}

fn is_thieving(zone: &Message) -> bool {
    zone.enumeration(FILL) == "ZFM_COPPER_THIEVING"
}

/// `copper`, `graphic`, `rule_area` or `teardrop`.
pub(super) fn kind(zone: &Message) -> Json {
    to_ours(KINDS, zone, "type")
}

/// What to call a zone in a text.
pub(super) fn called(zone: &Message) -> String {
    let name = zone.text("name");
    if name.is_empty() {
        return item_id(zone).to_owned();
    }
    name.to_owned()
}

/// A new zone with KiCad's settings for one, except that the clearance is 0.2 mm: the zone keeps the larger
/// distance of the net classes and rules anyway.
pub(super) fn new_zone(kind: &str) -> Message {
    let mut zone = Message::new("board.types.Zone")
        .with("type", kind)
        .with(BORDER, "ZBS_DIAGONAL_EDGE")
        .with(PITCH, nm(0.5));
    if is_rule_area(&zone) {
        zone.set(PLACEMENT, false);
        return zone;
    }
    for (path, value) in [
        (CONNECTION, "ZCS_THERMAL"),
        (ISLAND, "IRM_ALWAYS"),
        (FILL, "ZFM_SOLID"),
        (CORNERS, "ZCSM_NONE"),
        (HATCH_EDGE, "ZHFBM_USE_HATCH_THICKNESS"),
        (PATTERN, "TP_DOTS"),
    ] {
        zone.set(path, value);
    }
    for (path, value) in [
        (CLEARANCE, 0.2),
        (MIN_WIDTH, 0.25),
        (GAP, 0.5),
        (SPOKE, 0.5),
        (HATCH_WIDTH, 1.0),
        (HATCH_GAP, 1.5),
        (ELEMENT, 0.5),
        (ELEMENT_GAP, 1.0),
        (LINE_WIDTH, 0.3),
    ] {
        zone.set(path, nm(value));
    }
    zone.set(ISLAND_AREA, (10.0 * MM2) as i64)
        .set(HATCH_SMOOTHING, 0.1)
        .set(HATCH_HOLE, 0.15);
    zone
}

/// Whether two zones may be one: they have the net, the layers and the kind in common.
pub(super) fn are_alike(a: &Message, b: &Message) -> bool {
    let layers = |z: &Message| {
        let mut layers = z.enums("layers");
        layers.sort_unstable();
        layers
    };
    kind(a) == kind(b) && net_of(a) == net_of(b) && layers(a) == layers(b)
}

/// Whether the settings `given` say anything about what is filled.
pub(super) fn changes_copper(given: &Args) -> bool {
    let mut keys = OF_FILLED.iter().chain(&["layers", "keep_out"]);
    keys.any(|k| given.get(k).is_some())
}

/// Refuses settings that a zone of this kind does not have.
fn check_names(zone: &Message, given: &Args) -> Result<(), ApiError> {
    let first = |keys: &[&'static str]| keys.iter().find(|k| given.get(k).is_some()).copied();
    if is_rule_area(zone) {
        return first(&OF_FILLED).map_or(Ok(()), |key| {
            Err(invalid(format!(
                "{key} is for copper, not with keep_out or placement"
            )))
        });
    }
    if let Some(key) = first(&OF_RULE_AREAS) {
        return Err(invalid(format!(
            "{key} is for rule areas: {} is filled",
            called(zone)
        )));
    }
    let graphic = zone.enumeration("type") == "ZT_GRAPHICAL";
    match first(&OF_COPPER).filter(|_| graphic) {
        Some(key) => Err(invalid(format!(
            "{key} is for copper, not for zones on other layers"
        ))),
        None => Ok(()),
    }
}

/// Gives a zone the settings in `given`. Its place and layers are not among them.
///
/// # Errors
/// When one does not fit the zone or is out of KiCad's range.
pub(super) fn apply(zone: &mut Message, given: &Args, nets: &[Message]) -> Result<(), ApiError> {
    check_names(zone, given)?;
    if let Some(name) = given.text("name")? {
        zone.set("name", name);
    }
    if let Some(border) = given.object("border")? {
        choose(zone, &border, "style", BORDER, BORDERS)?;
        if let Some(pitch) = border.size("pitch")? {
            within("border.pitch", pitch, 0.1, 2.0)?;
            zone.set(PITCH, pitch);
        }
    }
    if is_rule_area(zone) {
        return apply_rules(zone, given);
    }
    let was_thermal = given.get("spoke_width").is_none() && given.get("min_width").is_some();
    if let Some(name) = given.text("net")? {
        zone.set(NET, known_net(nets, name)?.clone());
    }
    // Whole, says the schema.
    if let Some(priority) = given.number("priority")? {
        if !(0.0..=f64::from(u32::MAX)).contains(&priority) {
            return Err(invalid(format!(
                "priority is {priority}: it is a whole number from 0; 0 is filled last"
            )));
        }
        zone.set("priority", priority as i64);
    }
    for (key, path) in [
        ("clearance", CLEARANCE),
        ("thermal_gap", GAP),
        ("corner_radius", RADIUS),
    ] {
        if let Some(length) = given.distance(key)? {
            within(key, length, 0.0, 100.0)?;
            zone.set(path, length);
        }
    }
    for (key, path) in [("min_width", MIN_WIDTH), ("spoke_width", SPOKE)] {
        if let Some(length) = given.size(key)? {
            within(key, length, 0.025, 100.0)?;
            zone.set(path, length);
        }
    }
    if was_thermal {
        // KiCad fills no spokes that are thinner than the zone's copper may be.
        zone.set(SPOKE, zone.int(SPOKE).max(zone.int(MIN_WIDTH)));
    }
    choose(zone, given, "pads", CONNECTION, PADS)?;
    choose(zone, given, "islands", ISLAND, ISLANDS)?;
    choose(zone, given, "corner_smoothing", CORNERS, SMOOTHING)?;
    if given.text("corner_smoothing")? == Some("none") && given.get("corner_radius").is_none() {
        zone.set(RADIUS, 0);
    }
    if let Some(area) = given.number("min_island_area")? {
        if !(0.0..=1e6).contains(&area) {
            return Err(invalid(format!(
                "min_island_area is {area}: it is in square millimetres, from 0"
            )));
        }
        if given.get("islands").is_none() {
            zone.set(ISLAND, "IRM_AREA");
        }
        zone.set(ISLAND_AREA, (area * MM2).round() as i64);
    }
    choose(zone, given, "fill", FILL, FILLS)?;
    apply_hatch(zone, given)?;
    apply_thieving(zone, given)?;
    check(zone, given)
}

fn choose(
    zone: &mut Message,
    given: &Args,
    key: &str,
    path: &str,
    names: &'static Names,
) -> Result<(), ApiError> {
    if let Some(name) = given.text(key)? {
        zone.set(path, to_kicad(names, key, name)?);
    }
    Ok(())
}

fn within(key: &str, length: i64, least: f64, most: f64) -> Result<(), ApiError> {
    if (nm(least)..=nm(most)).contains(&length) {
        return Ok(());
    }
    Err(invalid(format!(
        "{key} is {}: KiCad takes {least} to {most}",
        to_mm(length)
    )))
}

fn apply_hatch(zone: &mut Message, given: &Args) -> Result<(), ApiError> {
    if zone.enumeration(FILL) != "ZFM_HATCHED" {
        if given.get("hatch").is_some() {
            return Err(invalid("hatch is for a zone with the fill hatched"));
        }
        return Ok(());
    }
    // Files of others can leave these at 0.
    let least = zone.int(MIN_WIDTH);
    for (path, times, usual) in [(HATCH_WIDTH, 4, 1.0), (HATCH_GAP, 6, 1.5)] {
        if zone.int(path) < least {
            zone.set(path, (least * times).max(nm(usual)));
        }
    }
    let Some(hatch) = given.object("hatch")? else {
        return Ok(());
    };
    for (key, path) in [("width", HATCH_WIDTH), ("gap", HATCH_GAP)] {
        if let Some(length) = hatch.size(key)? {
            if length < least {
                return Err(invalid(format!(
                    "hatch.{key} is below the min_width of {} mm",
                    to_mm(least)
                )));
            }
            zone.set(path, length);
        }
    }
    if let Some(angle) = hatch.number("angle")? {
        zone.set(HATCH_ANGLE, angle);
    }
    if let Some(share) = hatch.number("min_hole")? {
        if !(0.0..=1.0).contains(&share) {
            return Err(invalid("hatch.min_hole is a share from 0 to 1"));
        }
        zone.set(HATCH_HOLE, share);
    }
    choose(zone, &hatch, "edge", HATCH_EDGE, EDGES)?;
    let layers = zone.enums("layers");
    for offset in hatch.objects("offsets")? {
        let name = offset.needs_text("layer")?;
        let layer = layers.iter().find(|l| layer_name(l) == name);
        let layer = layer.ok_or_else(|| {
            invalid(format!(
                "hatch.offsets: {} is not on the layer {name}",
                called(zone)
            ))
        })?;
        let by = [
            offset.length("x")?.unwrap_or(0),
            offset.length("y")?.unwrap_or(0),
        ];
        let others = zone.messages("layer_properties");
        let others = others.filter(|p| p.enumeration("layer") != *layer).cloned();
        let mut all: Vec<_> = others.collect();
        if by != [0, 0] {
            all.push(
                Message::new("board.types.ZoneLayerProperties")
                    .with("layer", layer.as_str())
                    .with("hatching_offset", vector_nm(by)),
            );
        }
        zone.clear("layer_properties");
        for one in all {
            zone.push("layer_properties", one);
        }
    }
    Ok(())
}

fn apply_thieving(zone: &mut Message, given: &Args) -> Result<(), ApiError> {
    if !is_thieving(zone) {
        if given.get("thieving").is_some() {
            return Err(invalid("thieving is for a zone with the fill thieving"));
        }
        return Ok(());
    }
    if zone.enumeration("type") == "ZT_GRAPHICAL" {
        return Err(invalid("the fill thieving is for copper"));
    }
    if zone.enums("layers").len() != 1 {
        return Err(invalid(
            "a zone with the fill thieving is on one layer: add one for each",
        ));
    }
    if given.text("net")?.is_some_and(|n| !n.is_empty()) {
        return Err(invalid("the dots of a thieving fill are on no net"));
    }
    if given.text("pads")?.is_some_and(|p| p != "none") {
        return Err(invalid("a thieving fill joins no pads"));
    }
    zone.set(NET, Message::new("board.types.Net"))
        .set(CONNECTION, "ZCS_NONE");
    let Some(thieving) = given.object("thieving")? else {
        return Ok(());
    };
    choose(zone, &thieving, "pattern", PATTERN, PATTERNS)?;
    for (key, path) in [
        ("size", ELEMENT),
        ("gap", ELEMENT_GAP),
        ("line_width", LINE_WIDTH),
    ] {
        if let Some(length) = thieving.size(key)? {
            zone.set(path, length);
        }
    }
    if let Some(stagger) = thieving.flag("stagger")? {
        zone.set(STAGGER, stagger);
    }
    if let Some(angle) = thieving.number("angle")? {
        zone.set(PATTERN_ANGLE, angle);
    }
    Ok(())
}

fn apply_rules(zone: &mut Message, given: &Args) -> Result<(), ApiError> {
    if given.get("keep_out").is_some() {
        let kept_out = given.texts("keep_out")?;
        for what in KEPT_OUT {
            let field = format!("rule_area_settings.keepout_{what}");
            zone.set(&field, kept_out.contains(&what));
        }
    }
    if let Some(placement) = given.object("placement")? {
        choose(zone, &placement, "source", SOURCE, SOURCES)?;
        if let Some(name) = placement.text("name")? {
            zone.set(SOURCE_NAME, name);
        }
        let on = placement.flag("enabled")?.unwrap_or(true);
        if on && (zone.text(SOURCE_NAME).is_empty() || zone.enumeration(SOURCE) == "PRST_UNKNOWN") {
            return Err(invalid(
                "placement needs a source and the name of the sheet, component class or group",
            ));
        }
        zone.set(PLACEMENT, on);
    }
    if kept_out(zone).is_empty() && !zone.flag(PLACEMENT) {
        return Err(invalid(
            "a rule area keeps something out or places footprints: give keep_out or placement",
        ));
    }
    Ok(())
}

fn kept_out(zone: &Message) -> Vec<&'static str> {
    let on = |what: &&str| zone.flag(&format!("rule_area_settings.keepout_{what}"));
    KEPT_OUT.into_iter().filter(on).collect()
}

/// What the settings of a filled zone have to be together. Only for those given: a zone from elsewhere may have others.
fn check(zone: &Message, given: &Args) -> Result<(), ApiError> {
    let any = |keys: &[&str]| keys.iter().any(|k| given.get(k).is_some());
    let least = zone.int(MIN_WIDTH);
    let thermal =
        ["ZCS_THERMAL", "ZCS_PTH_THERMAL"].contains(&zone.enumeration(CONNECTION).as_str());
    if any(&["min_width", "spoke_width", "pads"]) && thermal && zone.int(SPOKE) < least {
        return Err(invalid(format!(
            "spoke_width is below the min_width of {} mm",
            to_mm(least)
        )));
    }
    let smoothed = ["ZCSM_CHAMFER", "ZCSM_FILLET"].contains(&zone.enumeration(CORNERS).as_str());
    if any(&["corner_smoothing", "corner_radius"]) && smoothed != (zone.int(RADIUS) > 0) {
        return Err(invalid(
            "corner_smoothing chamfer or fillet and a corner_radius above 0 need each other",
        ));
    }
    Ok(())
}

/// The settings of a zone by the names that [`apply`] reads, with its kind and lock.
pub(super) fn describe(zone: &Message, hidden: &Hidden) -> Map<String, Json> {
    let mut out = Map::new();
    let mut put = |key: &str, value: Json| {
        out.insert(key.to_owned(), value);
    };
    put("id", json!(item_id(zone)));
    if !zone.text("name").is_empty() {
        put("name", json!(zone.text("name")));
    }
    put("type", kind(zone));
    let layers = zone.enums("layers");
    let names: Vec<_> = layers.iter().map(|l| layer_name(l)).collect();
    put("layers", json!(names));
    if hidden.locked {
        put("locked", json!(true));
    }
    let length = |path: &str| mm(zone.int(path));
    let border = json!({ "style": to_ours(BORDERS, zone, BORDER), "pitch": length(PITCH) });
    put("border", border);
    if is_rule_area(zone) {
        put("keep_out", json!(kept_out(zone)));
        if zone.flag(PLACEMENT) || !zone.text(SOURCE_NAME).is_empty() {
            let placement = json!({
                "enabled": zone.flag(PLACEMENT),
                "source": to_ours(SOURCES, zone, SOURCE),
                "name": zone.text(SOURCE_NAME),
            });
            put("placement", placement);
        }
        return out;
    }
    put("priority", json!(zone.int("priority")));
    if layers.iter().any(|l| depth(l).is_some()) {
        put("net", json!(net_of(zone)));
        put("clearance", length(CLEARANCE));
        put("pads", to_ours(PADS, zone, CONNECTION));
        put("thermal_gap", length(GAP));
        put("spoke_width", length(SPOKE));
        put("islands", to_ours(ISLANDS, zone, ISLAND));
        if zone.enumeration(ISLAND) == "IRM_AREA" {
            put("min_island_area", json!(zone.int(ISLAND_AREA) as f64 / MM2));
        }
    }
    put("min_width", length(MIN_WIDTH));
    put("corner_smoothing", to_ours(SMOOTHING, zone, CORNERS));
    if zone.int(RADIUS) > 0 {
        put("corner_radius", length(RADIUS));
    }
    put("fill", to_ours(FILLS, zone, FILL));
    match zone.enumeration(FILL).as_str() {
        "ZFM_HATCHED" => {
            let mut hatch = json!({
                "width": length(HATCH_WIDTH),
                "gap": length(HATCH_GAP),
                "angle": zone.number(HATCH_ANGLE),
                "min_hole": zone.number(HATCH_HOLE),
                "edge": to_ours(EDGES, zone, HATCH_EDGE),
            });
            let offsets: Vec<_> = zone
                .messages("layer_properties")
                .filter_map(|p| {
                    let offset = p.message("hatching_offset")?;
                    let [x, y] = [offset.int("x_nm"), offset.int("y_nm")];
                    let layer = layer_name(&p.enumeration("layer"));
                    ([x, y] != [0, 0])
                        .then(|| json!({ "layer": layer, "x": to_mm(x), "y": to_mm(y) }))
                })
                .collect();
            if !offsets.is_empty() {
                hatch["offsets"] = json!(offsets);
            }
            put("hatch", hatch);
            if let Some(smoothing) = hidden.smoothing() {
                put("hatch_smoothing", smoothing);
            }
        }
        "ZFM_COPPER_THIEVING" => put(
            "thieving",
            json!({
                "pattern": to_ours(PATTERNS, zone, PATTERN),
                "size": length(ELEMENT),
                "gap": length(ELEMENT_GAP),
                "line_width": length(LINE_WIDTH),
                "stagger": zone.flag(STAGGER),
                "angle": zone.number(PATTERN_ANGLE),
            }),
        ),
        _ => {}
    }
    out
}

/// The corners of a line for an answer.
pub(super) fn corner_list(points: &[super::area::Corner]) -> Json {
    points.iter().map(|p| at(*p)).collect()
}
