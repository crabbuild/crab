use super::*;

#[test]
fn expand_list_of_strings() {
    let foreach_val: Value = serde_yaml::from_str("[raw_a, raw_b, raw_c]").unwrap();
    let do_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python clean.py ${item}"
            deps:
              - "${item}.csv"
            outs:
              - "${item}_clean.csv"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_foreach("preprocess", &foreach_val, &do_template, &ctx).unwrap();

    assert_eq!(results.len(), 3);
    assert_eq!(results[0].0.as_str(), "preprocess@raw_a");
    assert_eq!(results[1].0.as_str(), "preprocess@raw_b");
    assert_eq!(results[2].0.as_str(), "preprocess@raw_c");

    // Verify substitution in the first expanded stage.
    let stage0 = &results[0].1;
    let cmd = stage0.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd, "python clean.py raw_a");
}

#[test]
fn expand_dict_form() {
    let foreach_val: Value = serde_yaml::from_str(
        r#"
            uk:
              region: eu-west-1
              bucket: data-uk
            us:
              region: us-east-1
              bucket: data-us
            "#,
    )
    .unwrap();
    let do_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python sync.py --region ${item.region} --bucket ${item.bucket}"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_foreach("build", &foreach_val, &do_template, &ctx).unwrap();

    assert_eq!(results.len(), 2);
    // Dict iteration order in serde_yaml is insertion order.
    assert_eq!(results[0].0.as_str(), "build@uk");
    assert_eq!(results[1].0.as_str(), "build@us");

    let cmd0 = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert!(cmd0.contains("eu-west-1"));
    assert!(cmd0.contains("data-uk"));
}

#[test]
fn expand_list_of_dicts_uses_index_suffix() {
    let foreach_val: Value = serde_yaml::from_str(
        r#"
            - name: alpha
              lr: 0.01
            - name: beta
              lr: 0.001
            "#,
    )
    .unwrap();
    let do_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python train.py --name ${item.name} --lr ${item.lr}"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_foreach("train", &foreach_val, &do_template, &ctx).unwrap();

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].0.as_str(), "train@0");
    assert_eq!(results[1].0.as_str(), "train@1");

    let cmd0 = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd0, "python train.py --name alpha --lr 0.01");
}

#[test]
fn empty_list_returns_error() {
    let foreach_val: Value = serde_yaml::from_str("[]").unwrap();
    let do_template: Value = serde_yaml::from_str("cmd: echo hi").unwrap();
    let ctx = TemplateContext::empty();

    let err = expand_foreach("stage", &foreach_val, &do_template, &ctx).unwrap_err();
    assert!(matches!(err, WorkflowError::ForeachEmpty { .. }));
}

#[test]
fn empty_dict_returns_error() {
    let foreach_val: Value = serde_yaml::from_str("{}").unwrap();
    let do_template: Value = serde_yaml::from_str("cmd: echo hi").unwrap();
    let ctx = TemplateContext::empty();

    let err = expand_foreach("stage", &foreach_val, &do_template, &ctx).unwrap_err();
    assert!(matches!(err, WorkflowError::ForeachEmpty { .. }));
}

#[test]
fn global_context_vars_available_in_template() {
    let foreach_val: Value = serde_yaml::from_str("[a, b]").unwrap();
    let do_template: Value = serde_yaml::from_str(
        r#"
            cmd: "python ${codedir}/clean.py ${item}"
            "#,
    )
    .unwrap();

    let vars: Value = serde_yaml::from_str("codedir: src").unwrap();
    let ctx = TemplateContext::new(vars, Value::Mapping(serde_yaml::Mapping::new()), false);

    let results = expand_foreach("clean", &foreach_val, &do_template, &ctx).unwrap();
    let cmd0 = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd0, "python src/clean.py a");
}

#[test]
fn key_and_index_available_in_template() {
    let foreach_val: Value = serde_yaml::from_str("[alpha, beta]").unwrap();
    let do_template: Value = serde_yaml::from_str(
        r#"
            cmd: "echo ${key} ${index} ${item}"
            "#,
    )
    .unwrap();

    let ctx = TemplateContext::empty();
    let results = expand_foreach("test", &foreach_val, &do_template, &ctx).unwrap();

    let cmd0 = results[0].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd0, "echo alpha 0 alpha");

    let cmd1 = results[1].1.get("cmd").unwrap().as_str().unwrap();
    assert_eq!(cmd1, "echo beta 1 beta");
}

#[test]
fn sanitize_suffix_replaces_invalid_chars() {
    assert_eq!(sanitize_suffix("hello world"), "hello_world");
    assert_eq!(sanitize_suffix("a/b/c"), "a_b_c");
    assert_eq!(sanitize_suffix("valid-name_123"), "valid-name_123");
    assert_eq!(sanitize_suffix(""), "_");
}

#[test]
fn make_expanded_name_validates_base() {
    let err = make_expanded_name("123invalid", "suffix").unwrap_err();
    assert!(matches!(err, WorkflowError::StageNameInvalid { .. }));
}

#[test]
fn make_expanded_name_rejects_empty_suffix() {
    let err = make_expanded_name("valid", "").unwrap_err();
    assert!(matches!(err, WorkflowError::StageNameInvalid { .. }));
}
