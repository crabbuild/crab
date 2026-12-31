use std::collections::BTreeMap;

use super::*;

pub(super) const MAX_PAGES: usize = 1024;
pub(super) const MAX_PAGE_BYTES: u64 = 1024 * 1024;
pub(in crate::api::datasets) const MAX_SHARDS_PER_PAGE: usize = 1024;
const MAX_FIELDS: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api::datasets) struct Declaration {
    format: Format,
    schema: String,
    inventory: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    Parquet,
}

impl Declaration {
    pub(in crate::api::datasets) fn validate(&self) -> Result<(), Problem> {
        match self.format {
            Format::Parquet => {}
        }
        dataset_path(&self.schema)?;
        dataset_path(&self.inventory)?;
        Ok(())
    }

    pub(super) async fn resolve(&self, data: &Dataset) -> Result<(Schema, Vec<String>), Problem> {
        let schema: Schema = read_json(data, &self.schema).await?;
        schema.validate()?;
        let inventory: Inventory = read_json(data, &self.inventory).await?;
        if inventory.version != 1
            || inventory.pages.is_empty()
            || inventory.pages.len() > MAX_PAGES
            || inventory.pages.iter().collect::<HashSet<_>>().len() != inventory.pages.len()
        {
            return Err(Problem::Manifest(None));
        }
        for page in &inventory.pages {
            dataset_path(page)?;
        }
        Ok((schema, inventory.pages))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    version: u32,
    pages: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InventoryPage {
    version: u32,
    shards: Vec<Shard>,
}

pub(super) async fn shard_paths(
    data: &Dataset,
    schema: &Schema,
    input_pages: &[String],
) -> Result<Vec<String>, Problem> {
    let mut paths = Vec::<String>::new();
    let mut path_bytes = 0usize;
    for input in input_pages {
        for shard in read_page(data, input, schema).await? {
            path_bytes += shard.path.len();
            if paths.len() >= dataset_jobs::MAX_SHARDS as usize || path_bytes > MAX_PATH_BYTES {
                return Err(Error::Input("Dataset inventory exceeds its size limit").into());
            }
            paths.push(shard.path);
        }
    }
    if paths.iter().collect::<HashSet<_>>().len() != paths.len() {
        return Err(Error::Input("Dataset inventory contains duplicate shard paths").into());
    }
    Ok(paths)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Shard {
    pub(super) path: String,
    #[serde(default)]
    partition: BTreeMap<u32, serde_json::Value>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Schema {
    version: u32,
    pub(super) fields: Vec<Field>,
    pub(super) equality: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) profile: Vec<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Field {
    pub(super) id: u32,
    pub(super) name: String,
    #[serde(rename = "type")]
    pub(super) kind: Logical,
    pub(super) nullable: bool,
    pub(super) source: Vec<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Logical {
    Int64,
    Utf8,
    Boolean,
    Float64,
}

impl Schema {
    pub(super) fn validate(&self) -> Result<(), Problem> {
        if self.version != 1
            || self.fields.len() > MAX_FIELDS
            || !names(self.fields.iter().map(|field| field.name.as_str()))
            || self
                .fields
                .iter()
                .map(|field| field.id)
                .collect::<HashSet<_>>()
                .len()
                != self.fields.len()
            || self
                .fields
                .iter()
                .map(|field| &field.source)
                .collect::<HashSet<_>>()
                .len()
                != self.fields.len()
        {
            return Err(Problem::Manifest(None));
        }
        for field in &self.fields {
            if field.id == 0
                || field.source.is_empty()
                || field.source.len() > 1
                || !names(field.source.iter().map(String::as_str))
            {
                return Err(Problem::Manifest(None));
            }
        }
        if self.profile.len() > 3
            || self.profile.iter().collect::<HashSet<_>>().len() != self.profile.len()
            || self
                .profile
                .iter()
                .any(|&id| Some(id) == self.equality || !self.fields.iter().any(|f| f.id == id))
        {
            return Err(Problem::Layout(
                "Use up to three distinct profile field IDs in addition to the equality field.",
            ));
        }
        if self.equality.is_some_and(|id| {
            !self
                .fields
                .iter()
                .any(|field| field.id == id && matches!(field.kind, Logical::Int64))
        }) {
            return Err(Problem::Manifest(None));
        }
        Ok(())
    }
}

pub(super) async fn read_page(
    data: &Dataset,
    path: &str,
    schema: &Schema,
) -> Result<Vec<Shard>, Problem> {
    let page: InventoryPage = read_json(data, path).await?;
    if page.version != 1 || page.shards.is_empty() || page.shards.len() > MAX_SHARDS_PER_PAGE {
        return Err(Problem::Manifest(None));
    }
    for shard in &page.shards {
        dataset_path(&shard.path)?;
        if !parquet_path(&shard.path) {
            return Err(Problem::Manifest(None));
        }
        for (id, value) in &shard.partition {
            let field = schema
                .fields
                .iter()
                .find(|field| field.id == *id)
                .ok_or(Problem::Manifest(None))?;
            let valid = match field.kind {
                _ if value.is_null() => field.nullable,
                Logical::Int64 => value
                    .as_str()
                    .is_some_and(|value| value.parse::<i64>().is_ok()),
                Logical::Utf8 => value.as_str().is_some_and(|value| value.len() <= 4096),
                Logical::Boolean => value.is_boolean(),
                Logical::Float64 => value.is_number(),
            };
            if !valid {
                return Err(Problem::Manifest(None));
            }
        }
    }
    Ok(page.shards)
}

async fn read_json<T: serde::de::DeserializeOwned>(
    data: &Dataset,
    path: &str,
) -> Result<T, Problem> {
    let path = dataset_path(path)?;
    let metadata = data.snapshot.blob_metadata(&path, &data.operation).await?;
    if metadata.kind != EntryKind::Blob
        || metadata.classification != ContentClassification::OrdinaryGit
        || metadata.git_size > MAX_PAGE_BYTES
    {
        return Err(Problem::Manifest(None));
    }
    let bytes = data.operation.read_object(metadata.oid).await?.data;
    serde_json::from_slice(&bytes).map_err(|error| Problem::Manifest(Some(error)))
}
