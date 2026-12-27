use super::*;

const PITCH: i64 = 800_000;

/// The corners of a row of teeth on the x axis, as the autorouter makes them. `gap` is the straight track between two.
fn drawn(from: i64, teeth: i64, height: i64, gap: i64) -> Vec<[i64; 2]> {
    let cut = PITCH * 3 / 10;
    let end = height - cut * height.signum();
    let low = cut * height.signum();
    (0..teeth)
        .flat_map(|n| {
            let at = from + n * (PITCH + 2 * cut + gap);
            [
                [at, 0],
                [at + cut, low],
                [at + cut, end],
                [at + 2 * cut, height],
                [at + PITCH, height],
                [at + PITCH + cut, end],
                [at + PITCH + cut, low],
                [at + PITCH + 2 * cut, 0],
            ]
        })
        .collect()
}

/// Tracks through these corners, turned by 45 degrees times `turns`, in an order of no use.
fn lines(corners: &[[i64; 2]], turns: i32) -> Vec<Line> {
    let turn = |[x, y]: [i64; 2]| {
        let (sin, cos) = (f64::from(turns) * std::f64::consts::FRAC_PI_4).sin_cos();
        let (x, y) = (x as f64, y as f64);
        Point::new(
            (x * cos - y * sin).round() as i64,
            (x * sin + y * cos).round() as i64,
        )
    };
    let ends = corners.windows(2).filter(|ends| ends[0] != ends[1]);
    let mut lines: Vec<Line> = ends
        .enumerate()
        .map(|(n, ends)| {
            let [a, b] = [turn(ends[0]), turn(ends[1])];
            Line {
                ends: if n % 3 == 0 { [b, a] } else { [a, b] },
                layer: "BL_F_Cu".to_owned(),
                width: 200_000,
            }
        })
        .collect();
    lines.reverse();
    lines
}

/// KT-LIVE-10.7
#[test]
fn rows_of_teeth_are_found_in_every_direction() {
    for turns in 0..8 {
        for (height, gap) in [(2_000_000, 120_000), (-2_000_000, 120_000), (900_000, 0)] {
            let mut corners = vec![[-3_000_000, -1_000_000], [-2_000_000, 0]];
            corners.extend(drawn(0, 3, height, gap));
            corners.push([10_000_000, 0]);
            let found = rows(&lines(&corners, turns));
            let [row] = found.as_slice() else {
                panic!("{turns} {height}: {found:?}")
            };
            assert_eq!(row.teeth, 3);
            assert_eq!(row.tracks.len() as i64, 21 + if gap > 0 { 2 } else { 0 });
            // Read from either end, a side stays the same when the way is turned round.
            let along = direction(row.base[0], row.base[1]).0;
            let straight = direction(
                Point::new(0, 0),
                lines(&[[0, 0], [1000, 0]], turns)[0].ends[0],
            )
            .0;
            let forth = along[0] * straight[0] + along[1] * straight[1] > 0.0;
            assert_eq!(row.left, (height < 0) == forth, "{turns} {height}");
            assert!((row.height - height.abs() as f64).abs() < ROUNDING);
            assert!((row.pitch - PITCH as f64).abs() < ROUNDING);
            let tooth = drawn(0, 1, height, 0);
            let length = tooth.windows(2).map(|ends| {
                let [[a, b], [c, d]] = [ends[0], ends[1]];
                ((a - c) as f64).hypot((b - d) as f64)
            });
            let gain = 3.0 * (length.sum::<f64>() - (PITCH + 480_000) as f64);
            assert!((row.gain - gain).abs() < 3.0 * ROUNDING, "{}", row.gain);
            let mut more = row.more;
            more.sort_by(f64::total_cmp);
            let after = (10_000_000 - 3 * (PITCH + 480_000) - 2 * gap) as f64;
            assert!((more[0] - 2e6).abs() < ROUNDING && (more[1] - after).abs() < ROUNDING);
        }
    }
}

/// KT-LIVE-10.7
#[test]
fn a_pattern_cannot_extend_across_a_bend_at_either_end() {
    let mut corners = vec![[-2_000_000, -2_000_000]];
    corners.extend(drawn(0, 1, 2_000_000, 0));
    corners.push([3_280_000, 2_000_000]);
    let found = rows(&lines(&corners, 0));
    let [row] = found.as_slice() else {
        panic!("{found:?}")
    };
    assert!(row.more.iter().all(|&length| length < 1.0), "{row:?}");
}

/// KT-LIVE-10.7
#[test]
fn what_is_no_row_of_teeth_stays() {
    let bump = [
        [0, 0],
        [300_000, 300_000],
        [900_000, 300_000],
        [1_200_000, 0],
    ];
    assert_eq!(rows(&lines(&bump, 0)), []);
    let way = [
        [0, 0],
        [0, 5_000_000],
        [4_000_000, 9_000_000],
        [9_000_000, 9_000_000],
    ];
    assert_eq!(rows(&lines(&way, 1)), []);
    // A branch on a tooth: something hangs on it.
    let mut branch = lines(&drawn(0, 1, 2_000_000, 0), 0);
    let at = branch[3].ends[0];
    branch.push(Line {
        ends: [at, Point::new(at.x, at.y + 5_000_000)],
        layer: "BL_F_Cu".to_owned(),
        width: 200_000,
    });
    assert_eq!(rows(&branch), []);
    // A closed ring has no end to begin at.
    assert_eq!(rows(&lines(&[[0, 0], [9, 0], [9, 9], [0, 0]], 0)), []);
}

/// KT-LIVE-10.7
#[test]
fn an_arc_is_measured_along_its_curve() {
    let at = |x, y| vector(Point::new(x, y));
    let arc = Message::new("board.types.Arc")
        .with("net.name", "CLK")
        .with("start", at(1_000_000, 0))
        .with("mid", at(707_107, 707_107))
        .with("end", at(0, 1_000_000));
    let track = Message::new("board.types.Track")
        .with("net.name", "CLK")
        .with("start", at(0, 0))
        .with("end", at(3_000_000, 4_000_000));
    let length = copper(&[arc, track])["CLK"];
    assert!(
        (length - 5e6 - std::f64::consts::FRAC_PI_2 * 1e6).abs() < 10.0,
        "{length}"
    );
}

/// KT-LIVE-10.7
#[test]
fn opposite_length_errors_in_a_pair_do_not_cancel() {
    let track = |net: &str, length: i64| {
        Message::new("board.types.Track")
            .with("net.name", net)
            .with("start", vector(Point::new(0, 0)))
            .with("end", vector(Point::new(length, 0)))
    };
    let before = [track("D_P", 5_000_000), track("D_N", 6_000_000)];
    let wanted = copper(&before);
    let changed = |delta: i64| {
        [
            track("D_N", 6_000_000 - delta),
            track("D_P", 5_000_000 + delta),
        ]
    };
    assert!(same_lengths(&wanted, &changed(20_000)));
    assert!(!same_lengths(&wanted, &changed(20_001)));
    assert!(!same_lengths(&wanted, &[track("D_P", 11_000_000)]));
}
