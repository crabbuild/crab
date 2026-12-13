use super::*;
use tempfile::TempDir;

fn enable_hydra(root: &Path) {
    fs::create_dir_all(root.join(".crab")).unwrap();
    fs::write(root.join(CONFIG_REL), "[hydra]\nenabled = true\n").unwrap();
}

fn write_config_tree(root: &Path) {
    fs::create_dir_all(root.join("conf/dataset")).unwrap();
    fs::create_dir_all(root.join("conf/train/model")).unwrap();
    fs::create_dir_all(root.join("conf/train/optimizer")).unwrap();
    fs::write(
        root.join("conf/config.yaml"),
        "defaults:\n  - dataset: imagenette\n  - train/model: resnet\n  - train/optimizer: sgd\n",
    )
    .unwrap();
    fs::write(
        root.join("conf/dataset/imagenette.yaml"),
        "url: s3://imagenette\noutput_folder: imagenette\n",
    )
    .unwrap();
    fs::write(
        root.join("conf/train/model/resnet.yaml"),
        "name: ResNet\nsize: 50\n",
    )
    .unwrap();
    fs::write(
        root.join("conf/train/model/efficientnet.yaml"),
        "name: EfficientNet\nsize: b0\n",
    )
    .unwrap();
    fs::write(
        root.join("conf/train/optimizer/sgd.yaml"),
        "name: SGD\nlr: 0.001\n",
    )
    .unwrap();
    fs::write(
        root.join("conf/train/optimizer/adam.yaml"),
        "name: Adam\nlr: 0.0001\n",
    )
    .unwrap();
}

#[test]
fn disabled_hydra_returns_original_overrides() {
    let tmp = TempDir::new().unwrap();
    let overrides = BTreeMap::from([("train/model".to_owned(), "resnet".to_owned())]);

    let remaining = compose_if_enabled(tmp.path(), &overrides).unwrap();

    assert_eq!(remaining, overrides);
}

#[test]
fn composes_defaults_into_params_yaml() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    write_config_tree(tmp.path());

    let remaining = compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    assert!(remaining.is_empty());
    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("dataset:"));
    assert!(params.contains("output_folder: imagenette"));
    assert!(params.contains("model:"));
    assert!(params.contains("name: ResNet"));
    assert!(params.contains("optimizer:"));
    assert!(params.contains("lr: 0.001"));
}

#[test]
fn group_overrides_select_different_config_files() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    write_config_tree(tmp.path());
    let overrides = BTreeMap::from([
        ("train/model".to_owned(), "efficientnet".to_owned()),
        ("train.optimizer.lr".to_owned(), "0.01".to_owned()),
    ]);

    let remaining = compose_if_enabled(tmp.path(), &overrides).unwrap();

    assert_eq!(
        remaining,
        BTreeMap::from([("train.optimizer.lr".to_owned(), "0.01".to_owned())])
    );
    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("name: EfficientNet"));
    assert!(params.contains("size: b0"));
    assert!(params.contains("name: SGD"));
}

#[test]
fn package_directive_global_places_config_at_root() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf/env")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "defaults:\n  - env: prod\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("conf/env/prod.yaml"),
        "# @package _global_\ndb:\n  host: 10.0.0.11\nwebserver:\n  port: 443\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("db:\n  host: 10.0.0.11"));
    assert!(params.contains("webserver:\n  port: 443"));
    assert!(!params.contains("env:"));
}

#[test]
fn package_directive_expands_group_and_name_keywords() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf/db")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "defaults:\n  - db: mysql\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("conf/db/mysql.yaml"),
        "# @package _group_._name_\nhost: localhost\nport: 3306\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("db:\n  mysql:\n    host: localhost"));
    assert!(params.contains("port: 3306"));
}

#[test]
fn defaults_list_package_override_wins_over_package_directive() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf/db")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "defaults:\n  - db@primary: mysql\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("conf/db/mysql.yaml"),
        "# @package _global_\nhost: localhost\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("primary:\n  host: localhost"));
    assert!(!params.starts_with("host: localhost"));
}

#[test]
fn self_order_controls_primary_config_precedence() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf/db")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "defaults:\n  - db: mysql\n  - _self_\ndb:\n  user: root\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("conf/db/mysql.yaml"),
        "user: mysql\nport: 3306\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("user: root"));
    assert!(params.contains("port: 3306"));
}

#[test]
fn simple_interpolations_resolve_after_merge() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf/dataset")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "defaults:\n  - dataset: local\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("conf/dataset/local.yaml"),
        "dir: raw\nfile: data.csv\npath: ${dataset.dir}/${dataset.file}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("path: raw/data.csv"));
}

#[test]
fn relative_interpolations_resolve_sibling_parent_and_sequence_values() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "client:\n  host: localhost\n  port: 8080\n  url: http://${.host}:${.port}\n  description: Client of ${.url}\nmodel:\n  backbone:\n    out_features: [c4, c5]\n  head:\n    in_features: ${..backbone.out_features}\nfirst_feature: ${model.backbone.out_features.0}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    let value: Value = serde_yaml::from_str(&params).unwrap();
    assert_eq!(
        lookup_path(&value, "client.url").and_then(Value::as_str),
        Some("http://localhost:8080")
    );
    assert_eq!(
        lookup_path(&value, "client.description").and_then(Value::as_str),
        Some("Client of http://localhost:8080")
    );
    assert_eq!(
        lookup_path(&value, "model.head.in_features"),
        lookup_path(&value, "model.backbone.out_features")
    );
    assert_eq!(
        lookup_path(&value, "first_feature").and_then(Value::as_str),
        Some("c4")
    );
}

#[test]
fn join_resolver_resolves_nested_interpolation_args() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "dir: raw/data\nrelpath: dataset.csv\nfullpath: ${join:${dir},${relpath}}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("fullpath: raw/data/dataset.csv"));
}

#[test]
fn oc_decode_resolver_parses_inline_scalars_and_maps() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "enabled: ${oc.decode:true}\ncount: ${oc.decode:42}\nlabels: \"${oc.decode:{stage: train}}\"\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("enabled: true"));
    assert!(params.contains("count: 42"));
    assert!(params.contains("stage: train"));
}

#[test]
fn oc_decode_resolver_decodes_environment_values() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "port: ${oc.decode:${oc.env:CRAB_TEST_HYDRA_PORT}}\nnodes: ${oc.decode:${oc.env:CRAB_TEST_HYDRA_NODES}}\n",
    )
    .unwrap();
    // SAFETY: These env var names are unique to this test and are
    // reset immediately after composition.
    unsafe {
        std::env::set_var("CRAB_TEST_HYDRA_PORT", "3308");
        std::env::set_var("CRAB_TEST_HYDRA_NODES", "[host1, host2, host3]");
    }

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    unsafe {
        std::env::remove_var("CRAB_TEST_HYDRA_PORT");
        std::env::remove_var("CRAB_TEST_HYDRA_NODES");
    }
    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("port: 3308"));
    assert!(params.contains("- host1"));
    assert!(params.contains("- host2"));
    assert!(params.contains("- host3"));
}

#[test]
fn oc_decode_resolver_preserves_null_from_nested_resolver() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "timeout: ${oc.decode:${oc.env:CRAB_TEST_HYDRA_TIMEOUT,null}}\n",
    )
    .unwrap();
    // SAFETY: The env var name is unique to this test and is
    // removed before composition, so no other test relies on it.
    unsafe {
        std::env::remove_var("CRAB_TEST_HYDRA_TIMEOUT");
    }

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("timeout: null"));
}

#[test]
fn oc_create_resolver_builds_config_node_from_env_yaml() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "created: \"${oc.create:${oc.env:CRAB_TEST_HYDRA_CREATED}}\"\n",
    )
    .unwrap();
    // SAFETY: The env var name is unique to this test and is
    // reset immediately after composition.
    unsafe {
        std::env::set_var("CRAB_TEST_HYDRA_CREATED", "a: 10\nb: [x, y]\n");
    }

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    unsafe {
        std::env::remove_var("CRAB_TEST_HYDRA_CREATED");
    }
    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("a: 10"));
    assert!(params.contains("- x"));
    assert!(params.contains("- y"));
}

#[test]
fn oc_deprecated_resolver_reads_replacement_key() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "new_key: 10\nold_key: \"${oc.deprecated:new_key,'Use new_key'}\"\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("new_key: 10"));
    assert!(params.contains("old_key: 10"));
}

#[test]
fn oc_dict_resolvers_return_keys_and_values() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "workers:\n  node3: 10.0.0.2\n  node7: 10.0.0.9\nnodes: \"${oc.dict.keys: workers}\"\nips: \"${oc.dict.values: workers}\"\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("- node3"));
    assert!(params.contains("- node7"));
    assert!(params.contains("- 10.0.0.2"));
    assert!(params.contains("- 10.0.0.9"));
}

#[test]
fn oc_dict_resolver_rejects_non_mapping_nodes() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "workers: [node3, node7]\nnodes: \"${oc.dict.keys: workers}\"\n",
    )
    .unwrap();

    let err = compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap_err();
    match err {
        CrabError::Configuration { origin, .. } => {
            assert!(origin.contains("requires a mapping config node"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn oc_select_resolver_uses_default_when_key_is_missing() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "path: ${oc.select:output,/tmp}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("path: /tmp"));
}

#[test]
fn oc_select_resolver_reads_existing_key() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "output: /etc/config\npath: ${oc.select:output,/tmp}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("path: /etc/config"));
}

#[test]
fn oc_select_resolver_accepts_relative_key_and_default() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "runtime:\n  default: cpu\n  selected: ${oc.select:.device,${.default}}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("selected: cpu"));
}

#[test]
fn oc_select_resolver_accepts_quoted_colon_key() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "\"a:b\": 10\ngood: ${oc.select:'a:b'}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("good: 10"));
}

#[test]
fn oc_select_resolver_treats_missing_sentinel_as_null_or_default() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "missing: ???\nselect: ${oc.select:missing}\nwith_default: ${oc.select:missing,default value}\n",
    )
    .unwrap();

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("select: null"));
    assert!(params.contains("with_default: default value"));
}

#[test]
fn oc_env_resolver_uses_default_when_missing() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "user: ${oc.env:CRAB_TEST_HYDRA_MISSING_USER,crab}\n",
    )
    .unwrap();
    // SAFETY: The env var name is unique to this test and is
    // removed before composition, so no other test relies on it.
    unsafe {
        std::env::remove_var("CRAB_TEST_HYDRA_MISSING_USER");
    }

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("user: crab"));
}

#[test]
fn oc_env_resolver_preserves_null_default() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "secret: ${oc.env:CRAB_TEST_HYDRA_MISSING_SECRET,null}\n",
    )
    .unwrap();
    // SAFETY: The env var name is unique to this test and is
    // removed before composition, so no other test relies on it.
    unsafe {
        std::env::remove_var("CRAB_TEST_HYDRA_MISSING_SECRET");
    }

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("secret: null"));
}

#[test]
fn oc_env_resolver_reads_environment_value() {
    let tmp = TempDir::new().unwrap();
    enable_hydra(tmp.path());
    fs::create_dir_all(tmp.path().join("conf")).unwrap();
    fs::write(
        tmp.path().join("conf/config.yaml"),
        "user: ${oc.env:CRAB_TEST_HYDRA_USER,default}\n",
    )
    .unwrap();
    // SAFETY: The env var name is unique to this test and is
    // reset immediately after composition.
    unsafe {
        std::env::set_var("CRAB_TEST_HYDRA_USER", "configured");
    }

    compose_if_enabled(tmp.path(), &BTreeMap::new()).unwrap();

    unsafe {
        std::env::remove_var("CRAB_TEST_HYDRA_USER");
    }
    let params = fs::read_to_string(tmp.path().join(DEFAULT_OUTPUT)).unwrap();
    assert!(params.contains("user: configured"));
}
