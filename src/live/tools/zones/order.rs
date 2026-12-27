//! The order in which zones are filled, as KiCad's priorities.
//!
//! The zone with the higher number keeps its copper where two overlap. KiCad decides between equal numbers by
//! the identifiers of the zones, which looks random, so that zones put in order get different numbers.

/// One zone in the wanted order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rung {
    /// Its number so far.
    pub(super) priority: u32,
    /// Whether it was put here. Others may keep a number that they have in common.
    pub(super) placed: bool,
    /// Whether its number has to stay.
    pub(super) fixed: bool,
}

/// The numbers for zones in the wanted order, the lowest first. As few as possible change. `None` when the
/// fixed ones leave no numbers for the others.
pub(super) fn priorities(ladder: &[Rung]) -> Option<Vec<u32>> {
    // Every number less the steps below it: what stays may not go down along the ladder.
    let mut steps = 0_i64;
    let mut before: Option<&Rung> = None;
    let mut over = Vec::with_capacity(ladder.len());
    for rung in ladder {
        if let Some(b) = before {
            let may_be_equal = !b.placed && !rung.placed && b.priority == rung.priority;
            steps += i64::from(!may_be_equal);
        }
        before = Some(rung);
        over.push((steps, i64::from(rung.priority) - steps));
    }
    let most = i64::from(u32::MAX) - steps;
    // As many as can stay, among those rather the ones that were not put here. A fixed one counts for more than
    // all others together.
    let count = ladder.len() + 1;
    let weight = |r: &Rung| match (r.fixed, r.placed) {
        (true, _) => (count + 1) * count,
        (false, true) => count,
        (false, false) => count + 1,
    };
    let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(ladder.len());
    for (at, rung) in ladder.iter().enumerate() {
        let value = over[at].1;
        if !(0..=most).contains(&value) {
            best.push((0, None));
            continue;
        }
        let fits = (0..at).filter(|b| best[*b].0 > 0 && over[*b].1 <= value);
        let from = fits.max_by_key(|b| best[*b].0);
        let below = from.map_or(0, |b| best[b].0);
        best.push((below + weight(rung), from));
    }
    let mut stays = vec![false; ladder.len()];
    let mut at = (0..ladder.len()).max_by_key(|at| best[*at].0);
    while let Some(here) = at.filter(|at| best[*at].0 > 0) {
        stays[here] = true;
        at = best[here].1;
    }
    let mut level = 0;
    let mut out = Vec::with_capacity(ladder.len());
    for (at, rung) in ladder.iter().enumerate() {
        if stays[at] {
            level = over[at].1;
        } else if rung.fixed {
            return None;
        }
        out.push(u32::try_from(level + over[at].0).ok()?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ladder(numbers: &[u32], placed: &[usize]) -> Vec<Rung> {
        let rung = |(at, n): (usize, &u32)| Rung {
            priority: *n,
            placed: placed.contains(&at),
            fixed: false,
        };
        numbers.iter().enumerate().map(rung).collect()
    }

    #[test]
    fn only_what_moves_gets_another_number() {
        let of = |numbers: &[u32], placed: &[usize]| priorities(&ladder(numbers, placed)).unwrap();
        // In order already.
        assert_eq!(of(&[0, 1, 5], &[1]), [0, 1, 5]);
        // To the top, over zones that share a number.
        assert_eq!(of(&[0, 0, 0, 0], &[3]), [0, 0, 0, 1]);
        // To the bottom, where there is room below and where there is none.
        assert_eq!(of(&[9, 3, 4], &[0]), [0, 3, 4]);
        assert_eq!(of(&[9, 0, 1], &[0]), [9, 10, 11]);
        // Between two that leave a gap.
        assert_eq!(of(&[0, 9, 5], &[1]), [0, 1, 5]);
        assert_eq!(of(&[], &[]), [0_u32; 0]);
    }

    #[test]
    fn fixed_numbers_stay_or_it_does_not_work() {
        let mut rungs = ladder(&[9, 0, 1], &[0]);
        rungs[1].fixed = true;
        assert_eq!(priorities(&rungs), None);
        rungs[1].priority = 4;
        assert_eq!(priorities(&rungs), Some(vec![0, 4, 5]));
        assert_eq!(
            priorities(&ladder(&[u32::MAX, 3], &[1])),
            Some(vec![0, 3]),
            "nothing is above the largest number"
        );
    }
}
