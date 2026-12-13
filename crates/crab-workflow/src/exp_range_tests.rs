use super::*;

#[test]
fn range_basic_float() {
    let values = expand_param_value("range(0.001, 0.01, 0.003)").unwrap();
    assert_eq!(values, vec!["0.001", "0.004", "0.007"]);
}

#[test]
fn range_integer() {
    let values = expand_param_value("range(1, 5, 2)").unwrap();
    assert_eq!(values, vec!["1", "3"]);
}

#[test]
fn range_stop_only() {
    let values = expand_param_value("range(5)").unwrap();
    assert_eq!(values, vec!["0", "1", "2", "3", "4"]);
}

#[test]
fn range_start_stop_defaults_step() {
    let values = expand_param_value("range(0, 5)").unwrap();
    assert_eq!(values, vec!["0", "1", "2", "3", "4"]);
}

#[test]
fn range_named_step() {
    let values = expand_param_value("range(-5, step=-1)").unwrap();
    assert_eq!(values, vec!["0", "-1", "-2", "-3", "-4"]);
}

#[test]
fn range_zero_step_rejected() {
    let err = expand_param_value("range(1, 5, 0)").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn range_wrong_direction_rejected() {
    let err = expand_param_value("range(5, 1, 1)").unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn range_descending() {
    let values = expand_param_value("range(10, 1, -3)").unwrap();
    assert_eq!(values, vec!["10", "7", "4"]);
}

#[test]
fn range_float_step_formats_integral_values_as_float() {
    let values = expand_param_value("range(0, 10, 3.3)").unwrap();
    assert_eq!(values, vec!["0.0", "3.3", "6.6", "9.9"]);
}

#[test]
fn choice_function_values() {
    let values = expand_param_value("choice(resnet, efficientnet)").unwrap();
    assert_eq!(values, vec!["resnet", "efficientnet"]);
}

#[test]
fn comma_separated_values() {
    let values = expand_param_value("resnet,vgg,efficientnet").unwrap();
    assert_eq!(values, vec!["resnet", "vgg", "efficientnet"]);
}

#[test]
fn detects_sweep_expressions_for_queue_only_paths() {
    assert!(is_sweep_expression("choice(resnet, efficientnet)").unwrap());
    assert!(is_sweep_expression("range(1, 4)").unwrap());
    assert!(is_sweep_expression("resnet,vgg").unwrap());
    assert!(!is_sweep_expression("'resnet,vgg'").unwrap());
    assert!(!is_sweep_expression("[1, 2]").unwrap());
    assert!(!is_sweep_expression("resnet").unwrap());
}

#[test]
fn comma_separated_with_spaces() {
    let values = expand_param_value("a, b , c").unwrap();
    assert_eq!(values, vec!["a", "b", "c"]);
}

#[test]
fn nested_comma_value_is_not_split_as_sweep() {
    let values = expand_param_value("[1, 2]").unwrap();
    assert_eq!(values, vec!["[1, 2]"]);
}

#[test]
fn plain_scalar() {
    let values = expand_param_value("0.01").unwrap();
    assert_eq!(values, vec!["0.01"]);
}

#[test]
fn plain_string() {
    let values = expand_param_value("resnet").unwrap();
    assert_eq!(values, vec!["resnet"]);
}

#[test]
fn cartesian_product_two_params() {
    let params = vec![
        ("lr".to_owned(), vec!["0.01".to_owned(), "0.1".to_owned()]),
        (
            "arch".to_owned(),
            vec!["resnet".to_owned(), "vgg".to_owned()],
        ),
    ];
    let combos = cartesian_product(&params);
    assert_eq!(combos.len(), 4);
    assert_eq!(combos[0]["lr"], "0.01");
    assert_eq!(combos[0]["arch"], "resnet");
    assert_eq!(combos[1]["lr"], "0.01");
    assert_eq!(combos[1]["arch"], "vgg");
    assert_eq!(combos[2]["lr"], "0.1");
    assert_eq!(combos[2]["arch"], "resnet");
    assert_eq!(combos[3]["lr"], "0.1");
    assert_eq!(combos[3]["arch"], "vgg");
}

#[test]
fn cartesian_product_empty() {
    let params: Vec<(String, Vec<String>)> = vec![];
    let combos = cartesian_product(&params);
    assert_eq!(combos.len(), 1);
    assert!(combos[0].is_empty());
}

#[test]
fn cartesian_product_single_param() {
    let params = vec![(
        "x".to_owned(),
        vec!["1".to_owned(), "2".to_owned(), "3".to_owned()],
    )];
    let combos = cartesian_product(&params);
    assert_eq!(combos.len(), 3);
}
