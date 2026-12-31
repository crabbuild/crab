use gix_hash::ObjectId;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Assets, Features, Signed, Target, image_size, row, stable};

const KEY: [u8; 32] = [7; 32];
const OTHER_KEY: [u8; 32] = [8; 32];
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const EXPIRES: u64 = 2_000_000_000;
const ROW: u64 = 7;

fn commit() -> ObjectId {
    ObjectId::from_hex(COMMIT.as_bytes()).expect("commit hex")
}

fn assets() -> Assets<'static> {
    Assets {
        key: &KEY,
        base: "https://hub.test",
        repository: Uuid::from_u128(1),
        owner: "org",
        name: "data set",
        commit: commit(),
        config: "default",
        split: "train",
        credential: Uuid::from_u128(2),
        expires: EXPIRES,
    }
}

fn features(json: &Value) -> Features {
    Features::from_json(&json.to_string()).expect("features")
}

fn encode(declared: Value, cells: Value) -> Value {
    Value::Object(row(&features(&declared), cells, ROW, &assets()))
}

fn value(dtype: &str) -> Value {
    json!({"dtype": dtype, "_type": "Value"})
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0]);
    bytes
}

fn wav() -> Vec<u8> {
    b"RIFF\x24\0\0\0WAVEfmt ".to_vec()
}

/// The signed target and query of a `src` URL, decoded as the route decodes them.
fn parse(src: &str) -> (Vec<String>, Signed) {
    let url = url::Url::parse(src).expect("asset URL");
    let segments = url
        .path_segments()
        .expect("path")
        .map(|segment| urlencoding::decode(segment).expect("segment").into_owned())
        .collect();
    (segments, Signed::parse(url.query()).expect("signed query"))
}

fn verifies(src: &str, now: u64) -> bool {
    let (segments, signed) = parse(src);
    let [assets, owner, name, _, commit, _, config, split, row, file] = segments.as_slice() else {
        return false;
    };
    let target = Target {
        repository: Uuid::from_u128(1),
        commit: ObjectId::from_hex(commit.as_bytes()).expect("commit"),
        config,
        split,
        row: row.parse().expect("row"),
        cell: &signed.cell,
        file,
    };
    assets == "assets" && owner == "org" && name == "data set" && target.verify(&KEY, &signed, now)
}

#[test]
fn value_cells_keep_exact_64_bit_integers() {
    let encoded = encode(
        json!({"a": value("int64"), "b": value("int64"), "c": value("uint64")}),
        json!({"a": i64::MIN, "b": i64::MAX, "c": u64::MAX}),
    );
    assert_eq!(
        encoded.to_string(),
        r#"{"a":-9223372036854775808,"b":9223372036854775807,"c":18446744073709551615}"#
    );
}

#[test]
fn value_cells_encode_as_python_values() {
    let cases = [
        ("string", json!("text"), json!("text")),
        ("bool", json!(true), json!(true)),
        ("float64", json!(0.1), json!(0.1)),
        ("float32", json!(0.1), json!(0.10000000149011612)),
        ("float16", json!(0.099975586), json!(0.0999755859375)),
        ("binary", json!("00ff10"), json!("AP8Q")),
        ("large_binary", json!(""), json!("")),
        ("date32", json!("2020-01-31"), json!("2020-01-31")),
        ("date64", json!("2020-01-31T00:00:00"), json!("2020-01-31")),
        (
            "timestamp[ms]",
            json!("2020-01-01T00:00:00.123"),
            json!("2020-01-01T00:00:00.123000"),
        ),
        (
            "timestamp[s]",
            json!("2020-01-01T00:00:00"),
            json!("2020-01-01T00:00:00"),
        ),
        (
            "timestamp[ns, tz=UTC]",
            json!("2020-01-01T00:00:00.123456789Z"),
            json!("2020-01-01T00:00:00.123456Z"),
        ),
        (
            "timestamp[us, tz=+00:00]",
            json!("2020-01-01T00:00:00.000+00:00"),
            json!("2020-01-01T00:00:00Z"),
        ),
        (
            "timestamp[s, tz=-05:00]",
            json!("2019-12-31T19:00:00-05:00"),
            json!("2019-12-31T19:00:00-05:00"),
        ),
        ("time64[us]", json!("12:00:00.5"), json!("12:00:00.500000")),
        ("time32[s]", json!("12:00:00"), json!("12:00:00")),
        ("int8", Value::Null, Value::Null),
    ];
    for (dtype, input, expected) in cases {
        let encoded = encode(json!({"cell": value(dtype)}), json!({"cell": input}));
        assert_eq!(encoded["cell"], expected, "{dtype}");
    }
}

#[test]
fn class_label_cells_stay_integers() {
    let encoded = encode(
        json!({"label": {"names": ["cat", "dog"], "_type": "ClassLabel"}}),
        json!({"label": 1}),
    );
    assert_eq!(encoded, json!({"label": 1}));
}

#[test]
fn nested_cells_encode_recursively() {
    let encoded = encode(
        json!({
            "items": {"feature": {"id": value("uint64"), "blob": value("binary")}, "_type": "List"},
            "pair": {"b": value("float32"), "a": value("int64")},
            "sequence": {"feature": {"x": value("binary")}, "_type": "Sequence"},
        }),
        json!({
            "items": [{"blob": "ff", "id": u64::MAX, "extra": 1}, null],
            "pair": {"a": i64::MIN, "b": 0.5},
            "sequence": {"x": ["00", null]},
        }),
    );
    assert_eq!(
        encoded,
        json!({
            "items": [{"id": u64::MAX, "blob": "/w=="}, null],
            "pair": {"b": 0.5, "a": i64::MIN},
            "sequence": {"x": ["AA==", null]},
        })
    );
}

#[test]
fn missing_columns_encode_as_null() {
    let encoded = encode(json!({"a": value("int64")}), json!({}));
    assert_eq!(encoded, json!({"a": null}));
}

#[test]
fn image_cells_become_signed_sources_with_their_size() {
    let encoded = encode(
        json!({"image": {"_type": "Image"}}),
        json!({"image": {"bytes": hex(&png(3, 2)), "path": "a.png"}}),
    );
    let src = encoded["image"]["src"].as_str().expect("src");
    assert_eq!(
        (
            &encoded["image"]["height"],
            &encoded["image"]["width"],
            src.starts_with(&format!(
                "https://hub.test/assets/org/data%20set/--/{COMMIT}/--/default/train/7/image.png?"
            )),
            verifies(src, EXPIRES - 1),
        ),
        (&json!(2), &json!(3), true, true)
    );
}

#[test]
fn nested_image_sources_sign_their_cell_pointer() {
    let encoded = encode(
        json!({"frames/all": {"feature": {"_type": "Image"}, "_type": "List"}}),
        json!({"frames/all": [null, {"bytes": hex(&png(1, 1)), "path": null}]}),
    );
    let src = encoded["frames/all"][1]["src"].as_str().expect("src");
    assert_eq!(
        (
            &encoded["frames/all"][0],
            parse(src).1.cell.as_str(),
            verifies(src, 0)
        ),
        (&Value::Null, "/frames~1all/1", true)
    );
}

#[test]
fn image_cells_without_readable_bytes_encode_as_null() {
    for cell in [
        json!({"bytes": null, "path": "hf://datasets/org/data@main/a.png"}),
        json!({"bytes": "", "path": null}),
        json!({"bytes": "not hex", "path": null}),
        json!({"bytes": hex(b"plain text"), "path": null}),
    ] {
        let encoded = encode(json!({"image": {"_type": "Image"}}), json!({"image": cell}));
        assert_eq!(encoded["image"], Value::Null, "{cell}");
    }
}

#[test]
fn image_sizes_come_from_format_headers() {
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 17, 8];
    jpeg.extend([0, 2, 0, 3]);
    let mut bmp = b"BM".to_vec();
    bmp.resize(18, 0);
    bmp.extend(3i32.to_le_bytes());
    bmp.extend((-2i32).to_le_bytes());
    let mut lossless = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f".to_vec();
    lossless.extend((2u32 | 1 << 14).to_le_bytes());
    let mut extended = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\0\0\0\0".to_vec();
    extended.extend([2, 0, 0, 1, 0, 0]);
    let cases = [
        (png(3, 2), Some(("png", 3, 2))),
        (jpeg, Some(("jpg", 3, 2))),
        (b"GIF89a\x03\x00\x02\x00".to_vec(), Some(("gif", 3, 2))),
        (bmp, Some(("bmp", 3, 2))),
        (lossless, Some(("webp", 3, 2))),
        (extended, Some(("webp", 3, 2))),
        (vec![0xff, 0xd8, 0xff], None),
    ];
    for (bytes, expected) in cases {
        assert_eq!(image_size(&bytes), expected, "{bytes:02x?}");
    }
}

#[test]
fn audio_cells_become_signed_source_lists() {
    let cases = [
        (
            json!({"bytes": hex(&wav()), "path": null}),
            Some(("audio.wav", "audio/wav")),
        ),
        (
            json!({"bytes": hex(b"ID3\x04"), "path": "clip.mp3"}),
            Some(("audio.mp3", "audio/mpeg")),
        ),
        (
            json!({"bytes": hex(b"OggS"), "path": "zip://a/clip.opus::https://x/y.zip"}),
            Some(("audio.opus", "audio/ogg")),
        ),
        // The Reference_Viewer converts these to WAV; Crab serves stored bytes only.
        (json!({"bytes": hex(&wav()), "path": "clip.ogg"}), None),
        (json!({"bytes": null, "path": "clip.wav"}), None),
    ];
    for (cell, expected) in cases {
        let encoded = encode(
            json!({"audio": {"sampling_rate": 16000, "_type": "Audio"}}),
            json!({"audio": cell}),
        );
        let found = encoded["audio"].as_array().map(|sources| {
            let src = sources[0]["src"].as_str().expect("src");
            let (segments, _) = parse(src);
            (
                segments.last().cloned().unwrap_or_default(),
                sources[0]["type"].clone(),
                sources.len(),
                verifies(src, 0),
            )
        });
        assert_eq!(
            found,
            expected.map(|(file, media)| (file.to_owned(), json!(media), 1, true)),
            "{cell}"
        );
    }
}

#[test]
fn asset_signatures_bind_target_credential_and_expiry() {
    let src = assets().url(ROW, "/image", "image.png");
    let (_, signed) = parse(&src);
    let target = || Target {
        repository: Uuid::from_u128(1),
        commit: commit(),
        config: "default",
        split: "train",
        row: ROW,
        cell: "/image",
        file: "image.png",
    };
    let other_commit =
        ObjectId::from_hex(b"89abcdef0123456789abcdef0123456789abcdef").expect("hex");
    type Case<'a> = (&'a str, Target<'a>, &'a [u8; 32], Signed, u64, bool);
    let cases: [Case<'_>; 9] = [
        ("valid", target(), &KEY, parse(&src).1, EXPIRES - 1, true),
        ("expired", target(), &KEY, parse(&src).1, EXPIRES, false),
        ("other key", target(), &OTHER_KEY, parse(&src).1, 0, false),
        (
            "other row",
            Target {
                row: ROW + 1,
                ..target()
            },
            &KEY,
            parse(&src).1,
            0,
            false,
        ),
        (
            "other cell",
            Target {
                cell: "/other",
                ..target()
            },
            &KEY,
            parse(&src).1,
            0,
            false,
        ),
        (
            "other file",
            Target {
                file: "image.gif",
                ..target()
            },
            &KEY,
            parse(&src).1,
            0,
            false,
        ),
        (
            "other commit",
            Target {
                commit: other_commit,
                ..target()
            },
            &KEY,
            parse(&src).1,
            0,
            false,
        ),
        (
            "other credential",
            target(),
            &KEY,
            Signed {
                credential: Uuid::from_u128(3),
                ..parse(&src).1
            },
            0,
            false,
        ),
        (
            "extended expiry",
            target(),
            &KEY,
            Signed {
                expires: signed.expires + 60,
                ..parse(&src).1
            },
            0,
            false,
        ),
    ];
    for (case, target, key, signed, now, expected) in cases {
        assert_eq!(target.verify(key, &signed, now), expected, "{case}");
    }
}

#[test]
fn rows_with_asset_columns_are_not_stable() {
    let cases = [
        (
            json!({"a": value("int64"), "b": {"names": ["x"], "_type": "ClassLabel"}}),
            true,
        ),
        (
            json!({"a": {"x": {"feature": {"_type": "Audio"}, "_type": "List"}}}),
            false,
        ),
        (json!({"a": {"_type": "Image"}}), false),
    ];
    for (declared, expected) in cases {
        assert_eq!(stable(&features(&declared)), expected, "{declared}");
    }
}
