use super::*;

#[test]
fn expand_2x3_matrix() {
    let matrix_val: Value = serde_yaml::from_str(
        r#"
            model: [resnet, vgg]
            dataset: [imagenet, cifar10, coco]
            "#,
    )
    .unwrap();
    let stage_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python train.py --model ${item.model} --data ${item.dataset}"
            deps:
              - "data/${item.dataset}/"
            outs:
              - "models/${item.model}-${item.dataset}.pkl"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_matrix("train", &matrix_val, &stage_template, &ctx).unwrap();

    assert_eq!(results.len(), 6);

    // Verify expanded names follow the @val1-val2 pattern.
    let names: Vec<&str> = results.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"train@resnet-imagenet"));
    assert!(names.contains(&"train@resnet-cifar10"));
    assert!(names.contains(&"train@resnet-coco"));
    assert!(names.contains(&"train@vgg-imagenet"));
    assert!(names.contains(&"train@vgg-cifar10"));
    assert!(names.contains(&"train@vgg-coco"));

    // Verify substitution in one of the expanded stages.
    let resnet_imagenet = results
        .iter()
        .find(|(n, _)| n.as_str() == "train@resnet-imagenet")
        .unwrap();
    let cmd = resnet_imagenet.1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd, "python train.py --model resnet --data imagenet");

    let deps = resnet_imagenet
        .1
        .get("deps")
        .unwrap()
        .as_sequence()
        .unwrap();
    assert_eq!(deps[0].as_str().unwrap(), "data/imagenet/");

    let outs = resnet_imagenet
        .1
        .get("outs")
        .unwrap()
        .as_sequence()
        .unwrap();
    assert_eq!(outs[0].as_str().unwrap(), "models/resnet-imagenet.pkl");
}

#[test]
fn key_resolves_to_hyphen_joined_values() {
    let matrix_val: Value = serde_yaml::from_str(
        r#"
            model: [resnet]
            dataset: [imagenet]
            "#,
    )
    .unwrap();
    let stage_template: Value = serde_yaml::from_str(
        r#"
            cmd: "echo ${key}"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_matrix("train", &matrix_val, &stage_template, &ctx).unwrap();

    assert_eq!(results.len(), 1);
    let cmd = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd, "echo resnet-imagenet");
}

#[test]
fn complex_values_use_index_suffixes_and_preserve_item_tree() {
    let matrix_val: Value = serde_yaml::from_str(
        r#"
            labels:
              - [label1, label2, label3]
            config:
              - n_estimators: 150
                max_depth: 20
            "#,
    )
    .unwrap();
    let stage_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python train.py --trees ${item.config.n_estimators} --label ${item.labels[1]}"
            outs:
              - "${key}.pkl"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_matrix("train", &matrix_val, &stage_template, &ctx).unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0.as_str(), "train@labels0-config0");
    let cmd = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd, "python train.py --trees 150 --label label2");
    let outs = results[0].1.get("outs").unwrap().as_sequence().unwrap();
    assert_eq!(outs[0].as_str().unwrap(), "labels0-config0.pkl");
}

#[test]
fn empty_variable_list_returns_error() {
    let matrix_val: Value = serde_yaml::from_str(
        r#"
            model: [resnet, vgg]
            dataset: []
            "#,
    )
    .unwrap();
    let stage_template: Value = serde_yaml::from_str("cmd: echo hi").unwrap();
    let ctx = TemplateContext::empty();

    let err = expand_matrix("train", &matrix_val, &stage_template, &ctx).unwrap_err();
    match err {
        WorkflowError::MatrixEmpty { stage, variable } => {
            assert_eq!(stage, "train");
            assert_eq!(variable, "dataset");
        }
        other => panic!("expected WorkflowMatrixEmpty, got {other}"),
    }
}

#[test]
fn non_mapping_matrix_returns_error() {
    let matrix_val: Value = serde_yaml::from_str("[a, b, c]").unwrap();
    let stage_template: Value = serde_yaml::from_str("cmd: echo hi").unwrap();
    let ctx = TemplateContext::empty();

    let err = expand_matrix("train", &matrix_val, &stage_template, &ctx).unwrap_err();
    assert!(matches!(err, WorkflowError::TemplateInvalid { .. }));
}

#[test]
fn single_variable_matrix() {
    let matrix_val: Value = serde_yaml::from_str(
        r#"
            lr: ["0.001", "0.01", "0.1"]
            "#,
    )
    .unwrap();
    let stage_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python train.py --lr ${item.lr}"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_matrix("sweep", &matrix_val, &stage_template, &ctx).unwrap();

    assert_eq!(results.len(), 3);
    assert_eq!(results[0].0.as_str(), "sweep@0_001");
    assert_eq!(results[1].0.as_str(), "sweep@0_01");
    assert_eq!(results[2].0.as_str(), "sweep@0_1");

    let cmd0 = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd0, "python train.py --lr 0.001");
}

#[test]
fn global_context_available_in_matrix_template() {
    let matrix_val: Value = serde_yaml::from_str(
        r#"
            model: [resnet]
            "#,
    )
    .unwrap();
    let stage_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python ${codedir}/train.py --model ${item.model}"
            "#,
    )
    .unwrap();

    let vars: Value = serde_yaml::from_str("codedir: src").unwrap();
    let ctx = TemplateContext::new(vars, Value::Mapping(serde_yaml::Mapping::new()), false);

    let results = expand_matrix("train", &matrix_val, &stage_template, &ctx).unwrap();
    let cmd = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd, "python src/train.py --model resnet");
}

#[test]
fn cartesian_product_correctness() {
    let lists = vec![
        vec!["a".to_owned(), "b".to_owned()],
        vec!["1".to_owned(), "2".to_owned(), "3".to_owned()],
    ];
    let product = cartesian_product(&lists);
    assert_eq!(product.len(), 6);
    assert_eq!(product[0], vec!["a", "1"]);
    assert_eq!(product[1], vec!["a", "2"]);
    assert_eq!(product[2], vec!["a", "3"]);
    assert_eq!(product[3], vec!["b", "1"]);
    assert_eq!(product[4], vec!["b", "2"]);
    assert_eq!(product[5], vec!["b", "3"]);
}

#[test]
fn cartesian_product_single_list() {
    let lists = vec![vec!["x".to_owned(), "y".to_owned()]];
    let product = cartesian_product(&lists);
    assert_eq!(product.len(), 2);
    assert_eq!(product[0], vec!["x"]);
    assert_eq!(product[1], vec!["y"]);
}

#[test]
fn cartesian_product_empty_input() {
    let lists: Vec<Vec<String>> = vec![];
    let product = cartesian_product(&lists);
    assert_eq!(product.len(), 1);
    assert!(product[0].is_empty());
}

#[test]
fn numeric_matrix_values() {
    let matrix_val: Value = serde_yaml::from_str(
        r#"
            batch_size: [16, 32, 64]
            epochs: [10, 50]
            "#,
    )
    .unwrap();
    let stage_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python train.py --batch ${item.batch_size} --epochs ${item.epochs}"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_matrix("train", &matrix_val, &stage_template, &ctx).unwrap();

    assert_eq!(results.len(), 6);
    assert_eq!(results[0].0.as_str(), "train@16-10");

    let cmd = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd, "python train.py --batch 16 --epochs 10");
}

#[test]
fn sanitize_suffix_handles_special_chars() {
    assert_eq!(sanitize_suffix("hello-world"), "hello-world");
    assert_eq!(sanitize_suffix("a.b.c"), "a_b_c");
    assert_eq!(sanitize_suffix(""), "_");
    assert_eq!(sanitize_suffix("valid_name-123"), "valid_name-123");
}
