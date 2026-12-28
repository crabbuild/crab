use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use crab_remote_git::{EntryKind, PageCursor, Revision, TreeEntry};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Catalog, CatalogError, Failure, MAX_LISTED, Namespace, Reader, TableName};
use super::{file_name, git_path, read_failure, table_entry, tree};

const DEFAULT_SIZE: usize = 100;
const MAX_PAGE_SIZE: usize = 1_000;
const MAX_TOKEN_BYTES: usize = 16 * 1024;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Query {
    pub(super) parent: Option<String>,
    page_token: Option<String>,
    page_size: Option<usize>,
}

pub(super) enum List<'a> {
    Namespaces(Option<&'a Namespace>),
    Tables(&'a Namespace),
    Views(&'a Namespace),
    Children(Option<&'a Namespace>),
}

pub(super) enum Item {
    Namespace(Namespace),
    Table(TableName),
}

impl Item {
    fn rest_value(self) -> Value {
        match self {
            Self::Namespace(namespace) => json!(namespace.levels()),
            Self::Table(table) => {
                json!({"namespace": table.namespace.levels(), "name": table.name})
            }
        }
    }
}

pub(super) struct Page {
    pub(super) commit: String,
    pub(super) items: Vec<Item>,
    pub(super) next: Option<String>,
}

impl List<'_> {
    fn namespace(&self) -> Option<&Namespace> {
        match self {
            Self::Namespaces(parent) | Self::Children(parent) => *parent,
            Self::Tables(namespace) | Self::Views(namespace) => Some(namespace),
        }
    }

    fn field(&self) -> &'static str {
        match self {
            Self::Namespaces(_) => "namespaces",
            Self::Tables(_) | Self::Views(_) => "identifiers",
            Self::Children(_) => "children",
        }
    }

    async fn item(&self, reader: &Reader, entry: &TreeEntry) -> Result<Option<Item>, Failure> {
        let table = match self {
            Self::Namespaces(parent) | Self::Children(parent) if entry.kind == EntryKind::Tree => {
                return Ok(reader
                    .namespace_child(*parent, entry)
                    .await?
                    .map(Item::Namespace));
            }
            Self::Children(parent) => parent.and_then(|namespace| table_entry(namespace, entry)),
            Self::Tables(namespace) => table_entry(namespace, entry),
            Self::Views(namespace) if entry.kind == EntryKind::Blob => {
                tree::view_file_name(file_name(entry))
                    .and_then(|name| TableName::new((*namespace).clone(), name).ok())
            }
            Self::Namespaces(_) | Self::Views(_) => None,
        };
        Ok(table.map(Item::Table))
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Token {
    commit: String,
    after: Option<String>,
    offset: usize,
}

impl Token {
    fn encode(&self, key: &[u8; 32]) -> Result<String, CatalogError> {
        let mut payload = serde_json::to_vec(self)
            .map_err(|_| CatalogError::Internal("Could not encode the page token".into()))?;
        payload.extend_from_slice(blake3::keyed_hash(key, &payload).as_bytes());
        Ok(URL_SAFE_NO_PAD.encode(payload))
    }

    fn decode(value: &str, key: &[u8; 32]) -> Result<Self, CatalogError> {
        if value.len() > MAX_TOKEN_BYTES {
            return Err(invalid_token());
        }
        let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid_token())?;
        let payload_len = bytes.len().checked_sub(32).ok_or_else(invalid_token)?;
        let (payload, tag) = bytes.split_at(payload_len);
        let tag: [u8; 32] = tag.try_into().map_err(|_| invalid_token())?;
        if blake3::keyed_hash(key, payload) != blake3::Hash::from_bytes(tag) {
            return Err(invalid_token());
        }
        serde_json::from_slice(payload).map_err(|_| invalid_token())
    }

    fn cursor(&self) -> Result<Option<PageCursor>, CatalogError> {
        self.after
            .as_ref()
            .map(|after| {
                let bytes = URL_SAFE_NO_PAD.decode(after).map_err(|_| invalid_token())?;
                PageCursor::from_bytes(bytes).map_err(|_| invalid_token())
            })
            .transpose()
    }
}

fn invalid_token() -> CatalogError {
    CatalogError::BadRequest("Invalid Iceberg page token".into())
}

impl Catalog {
    pub(super) async fn find_tables(
        &self,
        query: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<String>, Option<String>), CatalogError> {
        if limit == 0 || query.len() > 4096 || self.reference.starts_with("refs/") {
            return Err(CatalogError::BadRequest(
                "Search requires a commit, a positive limit and at most 4096 bytes of text".into(),
            ));
        }
        let query = query.trim().to_ascii_lowercase();
        let scope = format!(
            "iceberg/search/v1\0{}\0{}\0{query}",
            self.repository.id, self.reference
        );
        let key = blake3::keyed_hash(&self.server.cursor_key, scope.as_bytes());
        let token = cursor
            .map(|value| Token::decode(value, key.as_bytes()))
            .transpose()?;
        let offset = token.map_or(0, |token| token.offset);
        let slot = self
            .server
            .iceberg
            .catalogs
            .acquire(self.repository.id, &self.reference)?;
        let mut index = slot.lock().await;
        // Even a warm search must resolve the pinned commit under current access.
        let reader = self.read().await?;
        let result = index.find(&reader, &query, offset, limit).await;
        drop(index);
        let (names, next) = reader.finish(result).await?;
        let next = next
            .map(|offset| {
                Token {
                    commit: self.reference.clone(),
                    after: None,
                    offset,
                }
                .encode(key.as_bytes())
            })
            .transpose()?;
        Ok((names, next))
    }

    pub(super) async fn list(&self, list: List<'_>, query: Query) -> Result<Value, CatalogError> {
        if query.page_size == Some(0) {
            return Err(CatalogError::BadRequest("pageSize must be positive".into()));
        }
        let paginated = query.page_token.is_some();
        let size = if paginated {
            query.page_size.unwrap_or(DEFAULT_SIZE).min(MAX_PAGE_SIZE)
        } else {
            MAX_LISTED
        };
        let field = list.field();
        let page = self
            .page(list, query.page_token.as_deref(), size, paginated)
            .await?;
        let items = page
            .items
            .into_iter()
            .map(Item::rest_value)
            .collect::<Vec<_>>();
        Ok(json!({field: items, "next-page-token": page.next}))
    }

    pub(super) async fn page(
        &self,
        list: List<'_>,
        token: Option<&str>,
        size: usize,
        paginated: bool,
    ) -> Result<Page, CatalogError> {
        let folder = list
            .namespace()
            .map_or_else(|| tree::ROOT.to_owned(), tree::namespace_folder);
        let scope = format!(
            "iceberg/page/v1\0{}\0{}\0{}\0{}\0{}",
            self.repository.id,
            self.reference,
            list.field(),
            matches!(list, List::Views(_)),
            folder,
        );
        let key = blake3::keyed_hash(&self.server.cursor_key, scope.as_bytes());
        let token = token
            .filter(|token| !token.is_empty())
            .map(|token| Token::decode(token, key.as_bytes()))
            .transpose()?;
        let after = token.as_ref().map(Token::cursor).transpose()?.flatten();
        let offset = token.as_ref().map_or(0, |token| token.offset);
        let reader = match token {
            Some(token) => {
                let revision = Revision::parse(&token.commit).map_err(read_failure)?;
                self.read_revision(&revision).await?
            }
            None => self.read().await?,
        };
        let commit = reader.snapshot.commit_oid().to_string();
        let result = async {
            if let Some(namespace) = list.namespace() {
                reader.namespace(namespace).await?;
            }
            reader
                .list_items(&list, &folder, after, offset, size, paginated)
                .await
        }
        .await;
        let (items, next) = reader.finish(result).await?;
        let next = next.map(|token| token.encode(key.as_bytes())).transpose()?;
        Ok(Page {
            commit,
            items,
            next,
        })
    }
}

impl Reader {
    pub(super) async fn catalog_page(
        &self,
        parent: Option<&Namespace>,
        token: Option<&Token>,
    ) -> Result<(Vec<Item>, Option<Token>), Failure> {
        let folder = parent.map_or_else(|| tree::ROOT.to_owned(), tree::namespace_folder);
        let after = token.map(Token::cursor).transpose()?.flatten();
        let offset = token.map_or(0, |token| token.offset);
        self.list_items(
            &List::Children(parent),
            &folder,
            after,
            offset,
            super::search::PAGE_SIZE,
            true,
        )
        .await
    }

    async fn list_items(
        &self,
        list: &List<'_>,
        folder: &str,
        mut after: Option<PageCursor>,
        mut offset: usize,
        size: usize,
        paginated: bool,
    ) -> Result<(Vec<Item>, Option<Token>), Failure> {
        let path = git_path(folder)?;
        let mut items = Vec::new();
        loop {
            let page = self.entry_page(&path, after.clone()).await?;
            for (index, entry) in page.items.iter().enumerate().skip(offset) {
                let Some(item) = list.item(self, entry).await? else {
                    continue;
                };
                if items.len() == size {
                    if !paginated {
                        return Err(CatalogError::BadRequest(
                            "This listing requires pagination. Start with an empty pageToken."
                                .into(),
                        )
                        .into());
                    }
                    // Keep the first eligible entry of the next result page.
                    return Ok((items, Some(self.list_token(after.as_ref(), index))));
                }
                items.push(item);
            }
            match page.next {
                // Bound browser work even when most entries are unrelated to the catalog.
                Some(next) if matches!(list, List::Children(_)) => {
                    return Ok((items, Some(self.list_token(Some(&next), 0))));
                }
                Some(next) => {
                    after = Some(next);
                    offset = 0;
                }
                None => return Ok((items, None)),
            }
        }
    }

    fn list_token(&self, after: Option<&PageCursor>, offset: usize) -> Token {
        Token {
            commit: self.snapshot.commit_oid().to_string(),
            after: after.map(|cursor| URL_SAFE_NO_PAD.encode(cursor.as_bytes())),
            offset,
        }
    }
}
