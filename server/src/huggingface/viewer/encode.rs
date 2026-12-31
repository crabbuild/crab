//! Reference_Viewer cell encoding and signed asset URLs.
//!
//! Rows arrive as Data Studio JSON, which `arrow_json` writes: exact 64-bit
//! integers, binary as lowercase hex and temporal values as ISO 8601. `row`
//! rewrites each cell as the Reference_Viewer's `get_cell_value` and its
//! `orjson` serializer do (`libcommon/viewer_utils/features.py` and
//! `libcommon/utils.py`). `Image` and `Audio` cells become signed URLs that
//! `asset` serves. A URL binds the repository, commit, cell, issuing
//! credential and expiry, and serving rechecks current read access.
use std::sync::Arc;

use arrow_schema::DataType;
use axum::{
    Extension,
    extract::{Path, RawQuery, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use crab_server_dataset_schema::{Feature, Features};
use gix_hash::ObjectId;
use serde_json::{Map, Number, Value, json};
use uuid::Uuid;

use super::{Request, error::ViewerError, pairs};
use crate::{
    api::datasets::{
        Problem,
        hub::{self as datasets, Window},
    },
    auth::Principal,
    huggingface::{Hub, HubError, xet},
    server::http::owner::Admission,
};

/// The asset route. Owner dispatch routes it by `{owner}/{name}`.
pub(super) const ROUTE: &str =
    "/assets/{owner}/{name}/--/{commit}/--/{config}/{split}/{row}/{file}";
/// How long asset URLs stay valid, as CAS tokens do.
const ASSET_SECONDS: u64 = 300;
/// Asset file extensions and their media types. Audio follows the
/// Reference_Viewer's `SUPPORTED_AUDIO_EXTENSION_TO_MEDIA_TYPE`.
const MEDIA: [(&str, &str); 9] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("bmp", "image/bmp"),
    ("wav", "audio/wav"),
    ("mp3", "audio/mpeg"),
    ("opus", "audio/ogg"),
    ("flac", "audio/flac"),
];

/// The grant identity asset URLs bind: a personal access token's ID and
/// expiry, or anonymous access, as Xet CAS tokens bind it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Credential {
    id: Uuid,
    expires: u64,
}

impl Credential {
    pub(super) fn of(principal: &Principal) -> Self {
        principal.personal_token().map_or(
            Self {
                id: Uuid::nil(),
                expires: u64::MAX,
            },
            |token| {
                let (id, expires) = token.grant_identity();
                Self { id, expires }
            },
        )
    }
}

/// Signs asset URLs for one Split of a pinned commit.
pub(super) struct Assets<'a> {
    key: &'a [u8; 32],
    base: &'a str,
    repository: Uuid,
    owner: &'a str,
    name: &'a str,
    commit: ObjectId,
    config: &'a str,
    split: &'a str,
    credential: Uuid,
    expires: u64,
}

impl<'a> Assets<'a> {
    pub(super) fn new(
        hub: &'a Hub,
        request: &'a Request,
        config: &'a str,
        split: &'a str,
    ) -> Result<Self, ViewerError> {
        let key = xet::signing_key(hub).map_err(|_| Problem::Capability)?;
        let query = &request.query;
        // The snapshot does not expose its repository; a rename in between
        // binds the URLs to the new UUID, which then fails verification.
        let repository = hub
            .server
            .repositories
            .get(&(query.owner.clone(), query.name.clone()))
            .ok_or(ViewerError::Dataset)?
            .id;
        Ok(Self {
            key,
            base: &request.base,
            repository,
            owner: &query.owner,
            name: &query.name,
            commit: request.snapshot.commit(),
            config,
            split,
            credential: request.credential.id,
            expires: xet::now()
                .saturating_add(ASSET_SECONDS)
                .min(request.credential.expires),
        })
    }

    fn url(&self, row: u64, cell: &str, file: &str) -> String {
        let target = Target {
            repository: self.repository,
            commit: self.commit,
            config: self.config,
            split: self.split,
            row,
            cell,
            file,
        };
        let signature = target.mac(self.key, self.credential, self.expires);
        let segment = |value: &str| urlencoding::encode(value).into_owned();
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("cell", cell)
            .append_pair("credential", &self.credential.simple().to_string())
            .append_pair("expires", &self.expires.to_string())
            .append_pair("signature", &signature.to_hex())
            .finish();
        format!(
            "{}/assets/{}/{}/--/{}/--/{}/{}/{row}/{file}?{query}",
            self.base,
            segment(self.owner),
            segment(self.name),
            self.commit,
            segment(self.config),
            segment(self.split),
        )
    }
}

/// Whether encoded rows of `features` can be cached: false when any column
/// can hold a credential-bound asset URL.
pub(super) fn stable(features: &Features) -> bool {
    !features
        .columns()
        .iter()
        .any(|(_, feature)| has_assets(feature))
}

fn has_assets(feature: &Feature) -> bool {
    match feature {
        Feature::Image | Feature::Audio(_) => true,
        Feature::List(item, _) | Feature::Sequence(item, _) => has_assets(item),
        Feature::Struct(fields) => fields.iter().any(|(_, field)| has_assets(field)),
        Feature::Value(_) | Feature::ClassLabel(_) => false,
    }
}

/// Encodes one Data Studio row as Reference_Viewer cells, one per feature.
/// A column the row lacks is `null`. Values whose shape does not match their
/// feature pass through unchanged.
pub(super) fn row(
    features: &Features,
    row: Value,
    row_idx: u64,
    assets: &Assets<'_>,
) -> Map<String, Value> {
    let mut cells = match row {
        Value::Object(cells) => cells,
        _ => Map::new(),
    };
    let encoder = Encoder {
        assets,
        row: row_idx,
    };
    let mut pointer = String::new();
    features
        .columns()
        .iter()
        .map(|(name, feature)| {
            let value = cells.remove(name).unwrap_or(Value::Null);
            let value = encoder.within(&mut pointer, name, |pointer| {
                encoder.cell(feature, value, pointer)
            });
            (name.clone(), value)
        })
        .collect()
}

struct Encoder<'a> {
    assets: &'a Assets<'a>,
    row: u64,
}

impl Encoder<'_> {
    /// Runs `encode` with `step` appended to the JSON pointer of the cell.
    fn within(
        &self,
        pointer: &mut String,
        step: &str,
        encode: impl FnOnce(&mut String) -> Value,
    ) -> Value {
        let length = pointer.len();
        pointer.push('/');
        pointer.push_str(&step.replace('~', "~0").replace('/', "~1"));
        let value = encode(pointer);
        pointer.truncate(length);
        value
    }

    fn cell(&self, feature: &Feature, value: Value, pointer: &mut String) -> Value {
        if value.is_null() {
            return value;
        }
        match feature {
            Feature::Value(dtype) => scalar(dtype.arrow(), value),
            Feature::ClassLabel(_) => value,
            // `Sequence` of a struct is stored as a struct of lists, as
            // `Feature::arrow` lays it out.
            Feature::Sequence(item, _) => match &**item {
                Feature::Struct(fields) if !fields.iter().all(|(_, field)| field.is_list()) => {
                    self.fields(fields, value, pointer, Self::items)
                }
                _ => self.items(item, value, pointer),
            },
            Feature::List(item, _) => self.items(item, value, pointer),
            Feature::Struct(fields) => self.fields(fields, value, pointer, Self::cell),
            Feature::Image => self.image(&value, pointer).unwrap_or(Value::Null),
            Feature::Audio(_) => self.audio(&value, pointer).unwrap_or(Value::Null),
        }
    }

    fn items(&self, item: &Feature, value: Value, pointer: &mut String) -> Value {
        let Value::Array(values) = value else {
            return value;
        };
        values
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                self.within(pointer, &index.to_string(), |pointer| {
                    self.cell(item, value, pointer)
                })
            })
            .collect()
    }

    /// Struct fields. Fields the features do not declare are dropped, as
    /// the Reference_Viewer drops them.
    fn fields(
        &self,
        fields: &[(String, Feature)],
        value: Value,
        pointer: &mut String,
        each: impl Fn(&Self, &Feature, Value, &mut String) -> Value,
    ) -> Value {
        let Value::Object(mut cell) = value else {
            return value;
        };
        let mut encoded = Map::new();
        for (name, field) in fields {
            let Some(value) = cell.remove(name) else {
                continue;
            };
            let value = self.within(pointer, name, |pointer| each(self, field, value, pointer));
            encoded.insert(name.clone(), value);
        }
        Value::Object(encoded)
    }

    /// `ImageSource`. Cells without bytes, such as path-only references,
    /// and formats whose size cannot be read encode as `null`.
    fn image(&self, value: &Value, pointer: &str) -> Option<Value> {
        let bytes = asset_bytes(value)?;
        let (extension, width, height) = image_size(&bytes)?;
        let src = self
            .assets
            .url(self.row, pointer, &format!("image.{extension}"));
        Some(json!({"src": src, "height": height, "width": width}))
    }

    /// A one-item `AudioSource` list. Formats the Reference_Viewer would
    /// convert to WAV encode as `null`, since Crab serves the stored bytes.
    fn audio(&self, value: &Value, pointer: &str) -> Option<Value> {
        let bytes = asset_bytes(value)?;
        let path = value.get("path").and_then(Value::as_str);
        let extension = audio_extension(path, &bytes)?;
        let media = media_type(extension)?;
        let src = self
            .assets
            .url(self.row, pointer, &format!("audio.{extension}"));
        Some(json!([{"src": src, "type": media}]))
    }
}

/// A `Value` cell as `orjson` writes the Python value `pyarrow` returns.
fn scalar(dtype: &DataType, value: Value) -> Value {
    match dtype {
        // Python widens to a double; the shortest `f32` text is exact.
        DataType::Float16 | DataType::Float32 => value
            .as_f64()
            .and_then(|float| Number::from_f64(f64::from(float as f32)))
            .map_or(value, Value::Number),
        DataType::Binary | DataType::LargeBinary | DataType::BinaryView => {
            match value.as_str().and_then(unhex) {
                Some(bytes) => base64::engine::general_purpose::STANDARD
                    .encode(bytes)
                    .into(),
                None => value,
            }
        }
        DataType::Timestamp(..) | DataType::Time32(_) | DataType::Time64(_) => {
            match value.as_str() {
                Some(text) => iso(text).into(),
                None => value,
            }
        }
        // `pyarrow` returns a `date`; `arrow_json` writes a midnight datetime.
        DataType::Date64 => match value.as_str().and_then(|text| text.split_once('T')) {
            Some((date, _)) => date.into(),
            None => value,
        },
        _ => value,
    }
}

/// Rewrites an `arrow_json` time or datetime as `orjson` writes it:
/// microseconds as six digits when nonzero, a zero UTC offset as `Z`.
fn iso(text: &str) -> String {
    let (body, offset) = match text.strip_suffix('Z') {
        Some(body) => (body, "Z"),
        None => {
            let time = text.find('T').map_or(0, |index| index + 1);
            match text[time..].rfind(['+', '-']) {
                Some(index) => text.split_at(time + index),
                None => (text, ""),
            }
        }
    };
    let offset = match offset {
        "+00:00" | "-00:00" => "Z",
        offset => offset,
    };
    let (core, fraction) = body.split_once('.').unwrap_or((body, ""));
    let micros: String = fraction
        .chars()
        .chain(std::iter::repeat('0'))
        .take(6)
        .collect();
    if micros == "000000" {
        format!("{core}{offset}")
    } else {
        format!("{core}.{micros}{offset}")
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    fn nibble(digit: u8) -> Option<u8> {
        char::from(digit)
            .to_digit(16)
            .and_then(|digit| u8::try_from(digit).ok())
    }
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|[high, low]| Some((nibble(*high)? << 4) | nibble(*low)?))
        .collect()
}

/// The stored bytes of an `Image` or `Audio` cell, `{"bytes", "path"}`.
fn asset_bytes(value: &Value) -> Option<Vec<u8>> {
    value
        .get("bytes")?
        .as_str()
        .and_then(unhex)
        .filter(|bytes| !bytes.is_empty())
}

fn media_type(extension: &str) -> Option<&'static str> {
    MEDIA
        .iter()
        .find(|(known, _)| *known == extension)
        .map(|(_, media)| *media)
}

/// The extension and pixel size of a PNG, JPEG, GIF, WebP or BMP image.
fn image_size(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    let u16be = |at: usize| Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u16le = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32be = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let i32le = |at: usize| Some(i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let u24le = |at: usize| {
        let field = bytes.get(at..at + 3)?;
        Some(u32::from(field[0]) | (u32::from(field[1]) << 8) | (u32::from(field[2]) << 16))
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16) == Some(b"IHDR") {
        return Some(("png", u32be(16)?, u32be(20)?));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("gif", u16le(6)?.into(), u16le(8)?.into()));
    }
    if bytes.starts_with(b"BM") {
        return Some(("bmp", i32le(18)?.unsigned_abs(), i32le(22)?.unsigned_abs()));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        let (width, height) = match bytes.get(12..16)? {
            b"VP8 " => (
                u32::from(u16le(26)? & 0x3fff),
                u32::from(u16le(28)? & 0x3fff),
            ),
            b"VP8L" => {
                let bits = u32::from_le_bytes(bytes.get(21..25)?.try_into().ok()?);
                (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff))
            }
            b"VP8X" => (1 + u24le(24)?, 1 + u24le(27)?),
            _ => return None,
        };
        return Some(("webp", width, height));
    }
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xff {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            0xff => at += 1,
            0x01 | 0xd0..=0xd7 => at += 2,
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                return Some(("jpg", u16be(at + 7)?.into(), u16be(at + 5)?.into()));
            }
            0xd9 | 0xda => return None,
            _ => at += 2 + usize::from(u16be(at + 2)?),
        }
    }
}

/// The Reference_Viewer's `get_audio_file_extension`, then its magic-number
/// inference. Returns `None` for formats it would convert to WAV.
fn audio_extension(path: Option<&str>, bytes: &[u8]) -> Option<&'static str> {
    // `os.path.splitext` of the first `::` part; leading dots name no extension.
    let declared = path
        .and_then(|path| path.split("::").next())
        .and_then(|path| {
            let file = path.rsplit('/').next()?;
            let stem = file.trim_start_matches('.');
            stem.rfind('.').map(|index| &stem[index + 1..])
        });
    if let Some(declared) = declared {
        return ["wav", "mp3", "opus", "flac"]
            .into_iter()
            .find(|known| *known == declared);
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return Some("wav");
    }
    if [&b"\xff\xfb"[..], b"\xff\xf3", b"\xff\xf2", b"ID3"]
        .iter()
        .any(|magic| bytes.starts_with(magic))
    {
        return Some("mp3");
    }
    bytes.starts_with(b"fLaC").then_some("flac")
}

/// What an asset URL signs, besides the credential and expiry.
struct Target<'a> {
    repository: Uuid,
    commit: ObjectId,
    config: &'a str,
    split: &'a str,
    row: u64,
    cell: &'a str,
    file: &'a str,
}

impl Target<'_> {
    fn mac(&self, key: &[u8; 32], credential: Uuid, expires: u64) -> blake3::Hash {
        xet::mac(
            key,
            &[
                b"viewer asset v1",
                self.repository.as_bytes(),
                self.commit.as_bytes(),
                self.config.as_bytes(),
                self.split.as_bytes(),
                &self.row.to_le_bytes(),
                self.cell.as_bytes(),
                self.file.as_bytes(),
                credential.as_bytes(),
                &expires.to_le_bytes(),
            ],
        )
    }

    /// Whether `signed` is this target's unexpired signature.
    fn verify(&self, key: &[u8; 32], signed: &Signed, now: u64) -> bool {
        // blake3::Hash compares in constant time.
        signed.expires > now && signed.signature == self.mac(key, signed.credential, signed.expires)
    }
}

/// The query of an asset URL.
struct Signed {
    cell: String,
    credential: Uuid,
    expires: u64,
    signature: blake3::Hash,
}

impl Signed {
    fn parse(query: Option<&str>) -> Option<Self> {
        let (mut cell, mut credential, mut expires, mut signature) = (None, None, None, None);
        for (key, value) in pairs(query) {
            match key.as_ref() {
                "cell" => cell = Some(value.into_owned()),
                "credential" => credential = Uuid::try_parse(&value).ok(),
                "expires" => expires = value.parse().ok(),
                "signature" => signature = blake3::Hash::from_hex(value.as_bytes()).ok(),
                _ => {}
            }
        }
        Some(Self {
            cell: cell?,
            credential: credential?,
            expires: expires?,
            signature: signature?,
        })
    }
}

fn denied() -> Response {
    HubError::new(StatusCode::FORBIDDEN, "The asset URL is invalid or expired").into_response()
}

/// Serves the bytes of a signed `Image` or `Audio` cell after checking the
/// signature, its expiry, and the issuing credential's current read access.
pub(super) async fn asset(
    State(hub): State<Hub>,
    Path((owner, name, commit, config, split, row, file)): Path<(
        String,
        String,
        String,
        String,
        String,
        u64,
        String,
    )>,
    RawQuery(query): RawQuery,
    admission: Option<Extension<Arc<Admission>>>,
) -> Response {
    let result = async {
        let signed = Signed::parse(query.as_deref()).ok_or_else(denied)?;
        let key = xet::signing_key(&hub).map_err(IntoResponse::into_response)?;
        let commit = ObjectId::from_hex(commit.as_bytes()).map_err(|_| denied())?;
        let media = file
            .rsplit_once('.')
            .and_then(|(_, extension)| media_type(extension))
            .ok_or_else(denied)?;
        let repository = hub
            .server
            .repositories
            .get(&(owner.clone(), name.clone()))
            .ok_or_else(denied)?;
        let target = Target {
            repository: repository.id,
            commit,
            config: &config,
            split: &split,
            row,
            cell: &signed.cell,
            file: &file,
        };
        if !target.verify(key, &signed, xet::now()) {
            return Err(denied());
        }
        let principal = grant(&hub, signed.credential)
            .await?
            .with_repository_owner(admission.map(|Extension(admission)| admission));
        let viewer = |problem: Problem| ViewerError::from(problem).into_response();
        let snapshot = datasets::open(
            &hub.server,
            &principal,
            &owner,
            &name,
            Some(&commit.to_string()),
        )
        .await
        .map_err(viewer)?;
        let window = Window {
            offset: row,
            length: 1,
        };
        let page = snapshot
            .page(&hub.server, &config, &split, window)
            .await
            .map_err(viewer)?;
        let bytes = page
            .rows
            .first()
            .filter(|found| found.row_idx == row)
            .and_then(|found| found.row.pointer(&signed.cell))
            .and_then(asset_bytes)
            .ok_or_else(|| ViewerError::NotFound.into_response())?;
        Ok::<_, Response>(
            (
                [
                    (header::CONTENT_TYPE, HeaderValue::from_static(media)),
                    (
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    ),
                    (
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("private, max-age=300"),
                    ),
                ],
                bytes,
            )
                .into_response(),
        )
    };
    result.await.unwrap_or_else(|response| response)
}

/// The principal an asset URL's credential names now, so revoked tokens
/// and grants stop serving before the URL expires.
#[expect(
    clippy::result_large_err,
    reason = "the asset handler returns rejections as ready axum responses"
)]
async fn grant(hub: &Hub, credential: Uuid) -> Result<Principal, Response> {
    if credential.is_nil() {
        return Ok(Principal::anonymous());
    }
    let auth = hub
        .server
        .auth
        .as_ref()
        .ok_or_else(|| HubError::unavailable().into_response())?;
    auth.personal_token_grant(credential)
        .await
        .map_err(|error| HubError::from_response(&error.into_response()).into_response())?
        .ok_or_else(denied)
}

#[cfg(test)]
#[path = "encode_tests.rs"]
mod tests;
