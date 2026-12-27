//! Rows of teeth that an autorouter drew, as tuning patterns of KiCad.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ecad_edit::Target as _;
use ecad_model::geometry::{Point, Shape};

use super::proto::Message;
use super::{ApiError, BurstBoard, geometry, item_id};

/// What [`BurstBoard::use_tuning_patterns`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Tuned {
    /// The nets whose teeth are tuning patterns now.
    pub nets: Vec<String>,
    /// The nets that keep their teeth as plain tracks, each with the reason.
    pub left: Vec<(String, String)>,
}

const TRACKS: [&str; 2] = ["KOT_PCB_TRACE", "KOT_PCB_ARC"];
const PATTERNS: [&str; 1] = ["KOT_PCB_GENERATOR"];
/// How far a corner of a tooth may be from its place, in nanometres: every point is rounded.
const ROUNDING: f64 = 20.0;
/// How much the copper of a net may differ in length afterwards, in nanometres.
const SAME_LENGTH: f64 = 20_000.0;
/// The least amplitude that KiCad's own tool starts with.
const LEAST_AMPLITUDE: i64 = 200_000;
/// These find no coupled tracks in a pair, so that a pattern takes its teeth away.
const NO_PAIRS: &str = "11.0.0-rc1";

/// A straight track.
struct Line {
    ends: [Point; 2],
    layer: String,
    width: i64,
}

/// Teeth in a row on one straight line.
#[derive(Debug, PartialEq)]
struct Row {
    /// The tracks that they are made of.
    tracks: Vec<usize>,
    /// The line below them, from the first tooth to the last.
    base: [Point; 2],
    /// The straight track that goes on at both ends, in nanometres.
    more: [f64; 2],
    teeth: usize,
    height: f64,
    /// Between the middles of the two legs of a tooth.
    pitch: f64,
    /// The first tooth is on the left, as KiCad has it.
    left: bool,
    /// What the teeth add to the length.
    gain: f64,
}

/// A direction and the distance.
fn direction(from: Point, to: Point) -> ([f64; 2], f64) {
    let length = from.distance(to);
    let step = [to.x - from.x, to.y - from.y].map(|n| n as f64 / length.max(1.0));
    (step, length)
}

/// Where `at` is on a line: along it, and to its side.
fn place([x, y]: [f64; 2], from: Point, at: Point) -> [f64; 2] {
    let [u, v] = [(at.x - from.x) as f64, (at.y - from.y) as f64];
    [u * x + v * y, v * x - u * y]
}

/// The height of one tooth and the distance between its legs: out, along and back, with corners cut at 45 degrees.
fn tooth(points: &[Point]) -> Option<(f64, f64)> {
    let &[first, .., last] = points else {
        return None;
    };
    let (along, _) = direction(first, last);
    let at: Vec<[f64; 2]> = points.iter().map(|&p| place(along, first, p)).collect();
    let &[p0, p1, p2, p3, p4, p5, p6, p7] = at.as_slice() else {
        return None;
    };
    let side = p3[1].signum();
    let same = |a: f64, b: f64| (a - b).abs() <= ROUNDING;
    // Along the line and away from it.
    let step = |a: [f64; 2], b: [f64; 2]| [b[0] - a[0], (b[1] - a[1]) * side];
    let cut = |[u, h]: [f64; 2], out: f64| u > ROUNDING && same(u, h * out);
    let leg = |[u, h]: [f64; 2], out: f64| same(u, 0.0) && h * out > ROUNDING;
    let [top, level] = step(p3, p4);
    (cut(step(p0, p1), 1.0)
        && leg(step(p1, p2), 1.0)
        && cut(step(p2, p3), 1.0)
        && top > ROUNDING
        && same(level, 0.0)
        && cut(step(p4, p5), -1.0)
        && leg(step(p5, p6), -1.0)
        && cut(step(p6, p7), -1.0))
    .then_some((p3[1], p5[0] - p1[0]))
}

/// The rows of teeth among tracks of one net.
fn rows(lines: &[Line]) -> Vec<Row> {
    chains(lines)
        .iter()
        .flat_map(|(points, tracks)| rows_of(points, tracks))
        .collect()
}

/// Tracks of one layer and width that follow each other without a branch, as points and the tracks between them.
fn chains(lines: &[Line]) -> Vec<(Vec<Point>, Vec<usize>)> {
    let key = |line: &Line, at: Point| (line.layer.clone(), line.width, at.x, at.y);
    let mut ends: HashMap<_, Vec<usize>> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        for at in line.ends {
            ends.entry(key(line, at)).or_default().push(index);
        }
    }
    let mut used = vec![false; lines.len()];
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        for start in line.ends {
            let through = ends.get(&key(line, start)).is_some_and(|at| at.len() == 2);
            if through || used.get(index) != Some(&false) {
                continue;
            }
            let (mut points, mut tracks, mut next) = (vec![start], Vec::new(), Some(index));
            let mut at = start;
            while let Some((track, line)) = next.and_then(|i| Some((i, lines.get(i)?))) {
                if std::mem::replace(&mut used[track], true) {
                    break;
                }
                at = if line.ends[0] == at {
                    line.ends[1]
                } else {
                    line.ends[0]
                };
                points.push(at);
                tracks.push(track);
                next = match ends.get(&key(line, at)).map(Vec::as_slice) {
                    Some(&[a, b]) => Some(if a == track { b } else { a }),
                    _ => None,
                };
            }
            out.push((points, tracks));
        }
    }
    out
}

fn rows_of(points: &[Point], tracks: &[usize]) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut start = 0;
    while let Some(first) = points.get(start..start + 8) {
        let Some((height, pitch)) = tooth(first) else {
            start += 1;
            continue;
        };
        let (along, _) = direction(first[0], first[7]);
        let on_line = |index: usize, after: usize| {
            let (Some(&at), Some(&before)) = (points.get(index), points.get(after)) else {
                return None;
            };
            let [far, aside] = place(along, first[0], at);
            let [near, offset] = place(along, first[0], before);
            (aside.abs() <= ROUNDING && offset.abs() <= ROUNDING && far > near)
                .then_some(far - near)
        };
        let (mut end, mut teeth, mut highest) = (start + 7, 1, height.abs());
        // The next tooth begins where this one ends, or after a straight track.
        while let Some((next, tall)) = [end, end + 1].into_iter().find_map(|next| {
            let straight = next == end || on_line(next, end).is_some();
            let shape = points.get(next..next + 8).filter(|_| straight)?;
            let (tall, _) = tooth(shape)?;
            on_line(next + 7, next).map(|_| (next, tall))
        }) {
            end = next + 7;
            teeth += 1;
            highest = highest.max(tall.abs());
        }
        let base = [first[0], points[end]];
        let length: f64 = points[start..=end]
            .windows(2)
            .map(|ends| ends[0].distance(ends[1]))
            .sum();
        let before = start.checked_sub(1).and_then(|at| on_line(start, at));
        out.push(Row {
            tracks: tracks[start..end].to_vec(),
            base,
            more: [before, on_line(end + 1, end)].map(Option::unwrap_or_default),
            teeth,
            height: highest,
            pitch,
            left: height < 0.0,
            gain: length - base[0].distance(base[1]),
        });
        start = end;
    }
    out
}

fn vector(at: Point) -> Message {
    Message::new("common.types.Vector2")
        .with("x_nm", at.x)
        .with("y_nm", at.y)
}

fn point(item: &Message, field: &str) -> Option<Point> {
    let [x, y] = geometry::point(item.message(field)?);
    Some(Point::new(x, y))
}

/// The length of the copper of tracks and arcs on each net, in nanometres.
fn copper(items: &[Message]) -> BTreeMap<&str, f64> {
    let length = |item: &Message| {
        let (start, end) = (point(item, "start")?, point(item, "end")?);
        let mid = (item.kind() == "Arc").then(|| point(item, "mid"));
        Some(match mid.flatten() {
            Some(mid) => match Shape::arc_through(start, mid, end) {
                Shape::Arc { radius, sweep, .. } => radius as f64 * sweep.to_radians().abs(),
                _ => start.distance(end),
            },
            None => start.distance(end),
        })
    };
    let mut lengths = BTreeMap::new();
    for item in items {
        if let Some(len) = length(item) {
            *lengths.entry(item.text("net.name")).or_default() += len;
        }
    }
    lengths
}

/// The two nets share a tuning target, but a gain on one cannot offset a loss on the other.
fn same_lengths(wanted: &BTreeMap<&str, f64>, now: &[Message]) -> bool {
    let current = copper(now);
    current.len() == wanted.len()
        && wanted.iter().all(|(net, length)| {
            current
                .get(net)
                .is_some_and(|actual| (actual - length).abs() <= SAME_LENGTH)
        })
}

/// A net, or the two of a pair, with its teeth.
struct Group {
    nets: Vec<String>,
    /// All its tracks, for the way back.
    before: Vec<Message>,
    /// Of each net. Those of a pair that belong together have the same place.
    rows: Vec<Vec<Row>>,
    /// The tracks of the teeth.
    teeth: Vec<String>,
    /// The straight tracks in their place.
    straight: Vec<Message>,
    /// KiCad's patterns.
    patterns: Vec<String>,
}

impl Group {
    fn name(&self) -> String {
        self.nets.join(", ")
    }

    /// The pattern for a row, on a line that may reach a little further than the teeth.
    fn pattern(&self, index: usize, target: i64) -> Option<Message> {
        let rows: Vec<&Row> = self
            .rows
            .iter()
            .map(|rows| rows.get(index))
            .collect::<Option<_>>()?;
        let first = rows.first()?;
        let count = rows.len() as f64;
        let mean = |value: fn(&Row) -> f64| rows.iter().map(|row| value(row)).sum::<f64>() / count;
        let (pitch, height) = (mean(|row| row.pitch), mean(|row| row.height).round() as i64);
        let (along, _) = direction(first.base[0], first.base[1]);
        let end = |at: Point, more: f64, sign: f64| {
            let more = (more - pitch / 2.0).clamp(0.0, 1.5 * pitch) * sign;
            let [x, y] = along.map(|n| (n * more).round() as i64);
            vector(Point::new(at.x + x, at.y + y))
        };
        let layer = self.straight.get(index)?.enumeration("layer");
        let mode = if self.nets.len() == 2 {
            "TPM_DIFF_PAIR"
        } else {
            "TPM_SINGLE"
        };
        let side = if first.left {
            "TPMS_LEFT"
        } else {
            "TPMS_RIGHT"
        };
        Some(
            Message::new("board.types.TuningPattern")
                .with("layer", layer.as_str())
                .with("origin", end(first.base[0], first.more[0], -1.0))
                .with("end", end(first.base[1], first.more[1], 1.0))
                .with("mode", mode)
                .with("settings.initial_side", side)
                // The other side can be the place of a neighbour that still waits for its teeth.
                .with("settings.single_sided", true)
                .with("settings.corner_style", "TPCS_ROUNDED")
                .with("settings.corner_radius_percent", 80)
                .with("settings.max_amplitude.value_nm", height)
                .with(
                    "settings.min_amplitude.value_nm",
                    height.min(LEAST_AMPLITUDE),
                )
                .with("settings.min_spacing.value_nm", pitch.round() as i64)
                .with("target_mode", "TPTM_LENGTH")
                .with("target_length.opt", target)
                // The length is what the router planned, also where a rule would allow more.
                .with("override_custom_rules", true),
        )
    }
}

/// Why a group keeps its teeth.
enum Kept {
    Because(String),
    Failed(ApiError),
}

impl From<ApiError> for Kept {
    fn from(error: ApiError) -> Self {
        Self::Failed(error)
    }
}

impl BurstBoard {
    /// Makes tuning patterns of KiCad out of the rows of teeth that an autorouter drew on these nets, so that they
    /// can be selected, dragged and tuned again there. The nets stay as long as they are. A row that KiCad cannot
    /// make, or whose pattern brings an error in KiCad's check, stays as it is.
    ///
    /// Every net takes a few steps of KiCad's undo.
    ///
    /// # Errors
    /// When KiCad does not answer, or did not take the way back.
    pub fn use_tuning_patterns(&mut self, nets: &[&str]) -> Result<Tuned, ApiError> {
        let mut out = Tuned::default();
        let mut groups = self.groups(nets, &mut out)?;
        if groups.is_empty() {
            return Ok(out);
        }
        let known = match self.checked.take() {
            Some(errors) => errors,
            None => self.errors()?.unwrap_or_default(),
        };
        let mut done = Vec::new();
        for mut group in groups.drain(..) {
            match self.convert(&mut group) {
                Ok(()) => done.push(group),
                Err(kept) => {
                    let why = match kept {
                        Kept::Because(why) => why,
                        Kept::Failed(error) if error.is_uncertain() => return Err(error),
                        Kept::Failed(error) => error.to_string(),
                    };
                    self.take_back(&group)?;
                    out.left.push((group.name(), why));
                }
            }
        }
        self.fill_again()?;
        let errors = self.errors()?.unwrap_or_default();
        if let Some(new) = errors.into_iter().find(|error| !known.contains(error)) {
            for group in done.drain(..) {
                self.take_back(&group)?;
                let why = format!("KiCad's check found an error with the patterns: {new}");
                out.left.push((group.name(), why));
            }
            self.fill_again()?;
        }
        out.nets = done.into_iter().flat_map(|group| group.nets).collect();
        Ok(out)
    }

    /// The nets with teeth, the two of a pair together.
    fn groups(&mut self, nets: &[&str], out: &mut Tuned) -> Result<Vec<Group>, ApiError> {
        let board = self.read()?.board;
        let name = |net: usize| board.nets.get(net).map(|net| net.name.as_str());
        let mut chosen: Vec<Vec<&str>> = Vec::new();
        let mut seen = BTreeSet::new();
        for &net in nets {
            let pair = board.diff_pairs.iter().find_map(|pair| {
                let both = [name(pair.positive)?, name(pair.negative)?];
                both.contains(&net).then(|| both.to_vec())
            });
            let group = pair.unwrap_or_else(|| vec![net]);
            if group.iter().all(|net| seen.insert(*net)) {
                chosen.push(group);
            }
        }
        let patterns = self.board().items(&PATTERNS)?;
        let held: BTreeSet<&str> = patterns
            .iter()
            .flat_map(|pattern| pattern.messages("members"))
            .map(|id| id.text("value"))
            .collect();
        let version = self.board().client().version()?.full;
        let mut groups = Vec::new();
        for nets in chosen {
            let before = self.board().items_by_net(&nets, &TRACKS)?;
            let Some(group) = group(&nets, before) else {
                continue;
            };
            let [first, rest @ ..] = group.rows.as_slice() else {
                continue;
            };
            let together = |rows: &Vec<Row>| {
                rows.len() == first.len()
                    && rows.iter().zip(first).all(|(a, b)| {
                        a.teeth == b.teeth && a.base[0].distance(b.base[0]) < a.pitch.max(b.pitch)
                    })
            };
            let locked = |item: &Message| item.enumeration("locked") == "LS_LOCKED";
            let in_pattern = |item: &Message| held.contains(item_id(item));
            let why = if group.before.iter().any(in_pattern) {
                "it has a tuning pattern already".to_owned()
            } else if group.before.iter().any(locked) {
                "a track of it is locked".to_owned()
            } else if !rest.iter().all(together) {
                "the teeth of the two nets are not side by side".to_owned()
            } else if !rest.is_empty() && version.contains(NO_PAIRS) {
                format!("KiCad {NO_PAIRS} cannot tune pairs")
            } else {
                groups.push(group);
                continue;
            };
            out.left.push((group.name(), why));
        }
        Ok(groups)
    }

    fn convert(&self, group: &mut Group) -> Result<(), Kept> {
        let board = self.board();
        let nets: Vec<&str> = group.nets.iter().map(String::as_str).collect();
        let wanted = copper(&group.before);
        board.commit("Make room for tuning patterns", |board| {
            board.delete(&group.teeth.iter().map(String::as_str).collect::<Vec<_>>())?;
            board.create(&group.straight)
        })?;
        let rows = group.rows.first().map_or(0, Vec::len);
        let base = copper(&board.items_by_net(&nets, &TRACKS)?)
            .values()
            .sum::<f64>();
        let gain = (wanted.values().sum::<f64>() - base) / nets.len() as f64;
        let tuned = || {
            board
                .items_by_net(&nets, &TRACKS)
                .map(|now| same_lengths(&wanted, &now))
        };
        let refused = || Kept::Because("KiCad did not make the teeth".to_owned());
        let mut target = 0;
        let mut made: Vec<Message> = Vec::new();
        for row in 0..rows {
            // KiCad says how long the net is without teeth, by its own way to measure.
            let pattern = group.pattern(row, target.max(1)).ok_or_else(refused)?;
            let new = board.create(&[pattern])?;
            let mut pattern = new.into_iter().next().ok_or_else(refused)?;
            group.patterns.push(item_id(&pattern).to_owned());
            if row == 0 {
                target = pattern.int("state.tuning_value") + gain.round() as i64;
                pattern = self.aim(pattern, target)?.ok_or_else(refused)?;
            }
            made.push(pattern);
            if tuned()? {
                break;
            }
        }
        // One that was too short alone says so until it is made again.
        for pattern in made {
            if pattern.enumeration("state.status") != "TPS_TUNED" {
                self.aim(pattern, target)?;
            }
        }
        if !tuned()? {
            return Err(refused());
        }
        Ok(())
    }

    /// Makes a pattern again with this length.
    fn aim(&self, mut pattern: Message, target: i64) -> Result<Option<Message>, ApiError> {
        pattern.clear("target_length");
        pattern.set("target_length.opt", target);
        Ok(self.board().update(&[pattern])?.into_iter().next())
    }

    /// Puts the teeth of a group back.
    fn take_back(&self, group: &Group) -> Result<(), ApiError> {
        let board = self.board();
        let nets: Vec<&str> = group.nets.iter().map(String::as_str).collect();
        let patterns: Vec<&str> = group.patterns.iter().map(String::as_str).collect();
        // KiCad puts straight tracks where the patterns were.
        board.delete(&patterns)?;
        let now = board.items_by_net(&nets, &TRACKS)?;
        let mut before = group.before.clone();
        for item in &mut before {
            item.clear("id");
        }
        board.commit("Plain teeth", |board| {
            board.delete(&now.iter().map(item_id).collect::<Vec<_>>())?;
            board.create(&before)
        })?;
        Ok(())
    }

    fn fill_again(&self) -> Result<(), ApiError> {
        let zones = self.board().items(&["KOT_PCB_ZONE"])?;
        if zones.is_empty() {
            return Ok(());
        }
        self.board().refill_zones(&[])
    }

    /// The tuning patterns with a track among `gone`: their ids and members.
    pub(super) fn patterns_with(
        &self,
        gone: &[&str],
    ) -> Result<BTreeMap<String, Vec<String>>, ApiError> {
        if gone.is_empty() {
            return Ok(BTreeMap::new());
        }
        let members = |pattern: &Message| -> Vec<String> {
            let ids = pattern.messages("members");
            ids.map(|id| id.text("value").to_owned()).collect()
        };
        let patterns = self.board().items(&PATTERNS)?.into_iter();
        Ok(patterns
            .map(|pattern| (item_id(&pattern).to_owned(), members(&pattern)))
            .filter(|(_, members)| members.iter().any(|id| gone.contains(&id.as_str())))
            .collect())
    }

    /// Removes the patterns that lost all their tracks. KiCad keeps them, and draws a straight track when one goes.
    pub(super) fn remove_empty(
        &self,
        patterns: &BTreeMap<String, Vec<String>>,
        gone: &[&str],
    ) -> Result<(), ApiError> {
        for (pattern, members) in patterns {
            if !members.iter().all(|id| gone.contains(&id.as_str())) {
                continue;
            }
            let ids = |items: Vec<Message>| -> BTreeSet<String> {
                items.iter().map(|item| item_id(item).to_owned()).collect()
            };
            let before = ids(self.board().items(&TRACKS)?);
            self.board().delete(&[pattern])?;
            let after = ids(self.board().items(&TRACKS)?);
            let new: Vec<&str> = after.difference(&before).map(String::as_str).collect();
            self.board().delete(&new)?;
        }
        Ok(())
    }
}

/// The teeth of a net or a pair. `None` when it has none.
fn group(nets: &[&str], before: Vec<Message>) -> Option<Group> {
    let (mut all, mut teeth, mut straight) = (Vec::new(), Vec::new(), Vec::new());
    for net in nets {
        let of_net = |item: &&Message| item.kind() == "Track" && item.text("net.name") == *net;
        let tracks: Vec<&Message> = before.iter().filter(of_net).collect();
        let lines: Vec<Line> = tracks
            .iter()
            .map(|item| {
                Some(Line {
                    ends: [point(item, "start")?, point(item, "end")?],
                    layer: item.enumeration("layer"),
                    width: item.int("width.value_nm"),
                })
            })
            .collect::<Option<_>>()?;
        let mut rows = rows(&lines);
        rows.sort_by(|a, b| b.gain.total_cmp(&a.gain));
        for row in &rows {
            let items = || row.tracks.iter().filter_map(|&track| tracks.get(track));
            teeth.extend(items().map(|item| item_id(item).to_owned()));
            let mut line = (*items().next()?).clone();
            line.clear("id");
            line.set("start", vector(row.base[0]));
            line.set("end", vector(row.base[1]));
            straight.push(line);
        }
        all.push(rows);
    }
    (!teeth.is_empty()).then(|| Group {
        nets: nets.iter().map(|&net| net.to_owned()).collect(),
        before,
        rows: all,
        teeth,
        straight,
        patterns: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
