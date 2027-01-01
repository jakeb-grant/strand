use super::motion::Enc;
use super::*;
use strand_scene::{Border, Corners, GradientStop, Length, Paint};

#[test]
fn values_round_trip_through_channels() {
    let white = Color::WHITE;
    let b = Extents {
        own: (80.0, 30.0),
        parent: (200.0, 100.0),
    };
    for (p, v) in [
        (Prop::X, PropValue::Number(4.0)),
        (Prop::Rotate, PropValue::Angle(30.0)),
        (
            Prop::Bg,
            PropValue::Color(Color::from_rgba8(10, 200, 30, 255)),
        ),
        (
            Prop::Border,
            PropValue::Border(Border {
                width: 2.0,
                paint: Paint::Solid(Color::BLACK),
            }),
        ),
        (Prop::Radius, PropValue::Corners(Corners::all(6.0))),
        (
            Prop::Fill,
            PropValue::Paint(Paint::Solid(Color::from_rgba8(10, 200, 30, 255))),
        ),
    ] {
        let e = encode(p, Some(&v), white, b).unwrap();
        let back = decode(p, &e);
        let e2 = encode(p, Some(&back), white, b).unwrap();
        assert_eq!(e, e2, "{p:?}");
    }
    // Lengths resolve against the boxes: a percentage offset of the
    // parent's, `radius: full` half the node's shorter side.
    let pct = |v: f32| PropValue::Length(Length::Percent(v));
    assert_eq!(
        encode(Prop::X, Some(&pct(5.0)), white, b),
        Some(Enc::One([10.0]))
    );
    assert_eq!(
        encode(Prop::Y, Some(&pct(50.0)), white, b),
        Some(Enc::One([50.0]))
    );
    let full = Some(Enc::Four([15.0; 4]));
    assert_eq!(
        encode(
            Prop::Radius,
            Some(&PropValue::Corners(Corners::FULL)),
            white,
            b
        ),
        full
    );
    assert_eq!(
        encode(
            Prop::Radius,
            Some(&PropValue::Keyword("full".into())),
            white,
            b
        ),
        full
    );
    // A gradient cannot interpolate: it snaps.
    let grad = PropValue::Paint(Paint::Linear {
        angle: 0.0,
        stops: vec![
            GradientStop {
                offset: 0.0,
                color: Color::BLACK,
            },
            GradientStop {
                offset: 1.0,
                color: Color::WHITE,
            },
        ],
    });
    assert_eq!(encode(Prop::Bg, Some(&grad), white, b), None);
    assert_eq!(encode(Prop::Fill, Some(&grad), white, b), None);
    // No `fill` draws in `color`: nothing to spring from.
    assert_eq!(encode(Prop::Fill, None, white, b), None);
    // `blur:` is the compositor's (its region is re-sent only when the
    // shape changes): it snaps.
    assert_eq!(
        encode(Prop::Blur, Some(&PropValue::Number(6.0)), white, b),
        None
    );
    assert_eq!(encode(Prop::Opacity, None, white, b), Some(Enc::One([1.0])));
}

#[test]
fn presets_expand() {
    assert_eq!(
        pose_props(&PropValue::Keyword("fade".into()), None),
        vec![(Prop::Opacity, PropValue::Number(0.0))]
    );
    let popin = PropValue::Call {
        name: "popin".into(),
        args: vec![PropValue::Number(0.8)],
    };
    assert_eq!(
        pose_props(&popin, None)[0],
        (Prop::Scale, PropValue::Number(0.8))
    );
    let slide = PropValue::Call {
        name: "slide".into(),
        args: vec![PropValue::Keyword("top".into())],
    };
    let r = LogicalRect::new(0.0, 0.0, 100.0, 30.0);
    assert_eq!(
        pose_props(&slide, Some(r)),
        vec![(Prop::Y, PropValue::Number(-30.0))]
    );
    assert!(pose_props(&PropValue::Keyword("none".into()), None).is_empty());
}

/// (M4) A `shader` node's uniforms spring channel by channel between
/// values, each along its own curve, one a value lacks being zero in it.
#[test]
fn shader_uniforms_spring_between_values() {
    use super::motion::PropMotion;
    use std::time::Duration;
    let b = Extents::default();
    let u = |speed: f32, tint: Color, angle: PropValue| {
        PropValue::Uniforms(vec![
            ("u_speed".into(), PropValue::Number(speed)),
            ("u_tint".into(), PropValue::Color(tint)),
            ("u_turn".into(), angle),
        ])
    };
    let from = u(0.0, Color::BLACK, PropValue::Angle(0.0));
    let to = u(10.0, Color::WHITE, PropValue::Angle(90.0));
    let ef = encode(Prop::Uniforms, Some(&from), Color::WHITE, b).unwrap();
    let et = encode(Prop::Uniforms, Some(&to), Color::WHITE, b).unwrap();
    assert_eq!(decode(Prop::Uniforms, &et), to, "round trip");
    let t0 = Duration::from_millis(1000);
    let mut m = PropMotion::rest(Prop::Uniforms, &ef, Some(t0), 1.0);
    let curve = |name: &str| match name {
        "u_tint" => Curve::Instant,
        _ => Curve::Spring(strand_scene::motion::SPATIAL),
    };
    let sent = |_: &str, _: &[f32]| true;
    assert!(m.send_uniforms(&et, &curve, &sent, (Some(t0), t0)));
    let mid = decode(
        Prop::Uniforms,
        &m.value(t0 + Duration::from_millis(60), true, START_LEAD),
    );
    let PropValue::Uniforms(entries) = &mid else {
        panic!("{mid:?}");
    };
    let PropValue::Number(speed) = entries[0].1 else {
        panic!("{mid:?}");
    };
    assert!(speed > 0.0 && speed < 10.0, "between: {speed}");
    let PropValue::Angle(turn) = entries[2].1 else {
        panic!("{mid:?}");
    };
    assert!(turn > 0.0 && turn < 90.0, "between: {turn}");
    assert_eq!(entries[1].1, PropValue::Color(Color::WHITE), "at once");
    // One sent elsewhere leaves the others on their way.
    let on = u(10.0, Color::BLACK, PropValue::Angle(90.0));
    let on = encode(Prop::Uniforms, Some(&on), Color::WHITE, b).unwrap();
    let mut was = m.clone();
    let at = t0 + Duration::from_millis(60);
    assert!(m.send_uniforms(&on, &curve, &sent, (Some(at), at)));
    let at = t0 + Duration::from_millis(90);
    let [a, b2] =
        [&mut was, &mut m].map(|m| decode(Prop::Uniforms, &m.value(at, true, START_LEAD)));
    let (PropValue::Uniforms(a), PropValue::Uniforms(b2)) = (a, b2) else {
        panic!("uniforms");
    };
    assert_eq!((&a[0], &a[2]), (&b2[0], &b2[2]));
    assert_eq!(b2[1].1, PropValue::Color(Color::BLACK));
    assert!(m.settled(t0 + Duration::from_secs(5)));
    // One it lacked comes from zero, one that goes ends there, and a `0`
    // is of the kind the other side has.
    let end = t0 + Duration::from_secs(5);
    let next = PropValue::Uniforms(vec![
        ("u_d".into(), PropValue::Duration(Duration::from_secs(1))),
        ("u_speed".into(), PropValue::Number(0.0)),
        ("u_turn".into(), PropValue::Number(0.0)),
    ]);
    let next = encode(Prop::Uniforms, Some(&next), Color::WHITE, b).unwrap();
    assert!(m.send_uniforms(&next, &curve, &sent, (Some(end), end)));
    let mid = m.value(end + Duration::from_millis(60), true, START_LEAD);
    let PropValue::Uniforms(u) = decode(Prop::Uniforms, &mid) else {
        panic!("uniforms");
    };
    let [(_, d), (_, speed), (_, tint), (_, turn)] = &u[..] else {
        panic!("{u:?}");
    };
    assert!(matches!(d, PropValue::Duration(d) if (0.1..0.9).contains(&d.as_secs_f32())));
    assert!(matches!(speed, PropValue::Number(v) if (1.0..9.0).contains(v)));
    assert_eq!(*tint, PropValue::Color(Color::TRANSPARENT), "at once");
    assert!(matches!(turn, PropValue::Angle(v) if (9.0..81.0).contains(v)));
    // A value that cannot spring: it snaps.
    let on = PropValue::Uniforms(vec![("u_on".into(), PropValue::Bool(true))]);
    assert_eq!(encode(Prop::Uniforms, Some(&on), Color::WHITE, b), None);
}
