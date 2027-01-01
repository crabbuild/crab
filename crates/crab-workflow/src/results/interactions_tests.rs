use super::*;

fn line() -> Value {
    json!({"mark":"line", "encoding":{"x":{"field":"step","type":"quantitative","title":"Epoch"}, "y":{"field":"value","type":"quantitative"}},
        "params":[{"name":"threshold","value":0.5}]})
}

fn bounds() -> BTreeMap<String, AxisRange> {
    BTreeMap::from([(
        "step".into(),
        AxisRange {
            lower: 0.0,
            upper: 10.0,
        },
    )])
}

#[test]
fn linked_coordinates_require_equal_labels_scales_and_domains() {
    let original = augment(&mut line(), &bounds(), &BTreeSet::new())
        .unwrap()
        .unwrap();
    let mut variants = vec![line(), line(), line()];
    variants[0]["encoding"]["x"]["title"] = json!("Seconds");
    variants[1]["encoding"]["x"]["scale"] = json!({"zero":false});
    variants[2]["encoding"]["x"]["scale"] = json!({"domain":[1,9]});
    for mut spec in variants {
        let different = augment(&mut spec, &bounds(), &BTreeSet::new())
            .unwrap()
            .unwrap();
        assert_ne!(different.key, original.key);
    }
    assert_eq!(
        augment(&mut line(), &bounds(), &BTreeSet::new())
            .unwrap()
            .unwrap(),
        original
    );
}

#[test]
fn hover_uses_the_encoded_reference_for_literal_column_names() {
    let mut spec = line();
    spec["encoding"]["x"]["field"] = json!(r"epoch\.step\[0\]");
    let limits = BTreeMap::from([("epoch.step[0]".into(), bounds()["step"])]);
    let axis = augment(&mut spec, &limits, &BTreeSet::new())
        .unwrap()
        .unwrap();
    assert_eq!(axis.field, "epoch.step[0]");
    assert_eq!(
        spec["layer"][1]["params"][0]["select"]["fields"][0],
        spec["encoding"]["x"]["field"]
    );
}

#[test]
fn authored_parameters_survive_and_reserved_names_fail_visibly() {
    let mut spec = line();
    augment(&mut spec, &bounds(), &BTreeSet::new()).unwrap();
    assert_eq!(spec["params"][0], json!({"name":"threshold","value":0.5}));
    let mut conflict = line();
    conflict["params"][0]["name"] = json!("crab_domain");
    assert!(augment(&mut conflict, &bounds(), &BTreeSet::new()).is_err());
}

#[test]
fn transformed_coordinates_are_left_authored_without_unproven_linkage() {
    let mut spec = line();
    spec["transform"] = json!([{"filter":"datum.step > 3"}]);
    let authored = spec.clone();
    assert_eq!(
        augment(&mut spec, &bounds(), &BTreeSet::new()).unwrap(),
        None
    );
    assert_eq!(spec, authored);
}

#[test]
fn frozen_ranges_refuse_unknown_out_of_bounds_and_tampered_parameters() {
    let mut spec = line();
    let interaction = augment(&mut spec, &bounds(), &BTreeSet::new())
        .unwrap()
        .unwrap();
    let chart = Chart {
        key: "loss".into(),
        title: "Loss".into(),
        state: super::super::Availability::Present,
        reason: None,
        spec: Some(spec),
        points: 2,
        displayed_points: 2,
        reduction: None,
        interaction: Some(interaction.clone()),
        images: Vec::new(),
    };
    let mut charts = vec![chart];
    for (key, range) in [
        (
            digest(b"unknown"),
            AxisRange {
                lower: 1.0,
                upper: 2.0,
            },
        ),
        (
            interaction.key.clone(),
            AxisRange {
                lower: -1.0,
                upper: 2.0,
            },
        ),
        (
            interaction.key.clone(),
            AxisRange {
                lower: 2.0,
                upper: 1.0,
            },
        ),
        (
            interaction.key.clone(),
            AxisRange {
                lower: f64::NAN,
                upper: 2.0,
            },
        ),
    ] {
        assert!(apply_axes(&mut charts.clone(), &BTreeMap::from([(key, range)])).is_err());
    }
    let ranges = BTreeMap::from([(
        interaction.key,
        AxisRange {
            lower: 2.0,
            upper: 6.0,
        },
    )]);
    apply_axes(&mut charts, &ranges).unwrap();
    verify_axes(&charts, &ranges).unwrap();
    assert!(verify_axes(&charts, &BTreeMap::new()).is_err());
}
