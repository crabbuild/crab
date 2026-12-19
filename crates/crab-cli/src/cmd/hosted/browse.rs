//! Reads against a single server-resolved Git snapshot.
use clap::{Args, Subcommand};
use std::fmt::Write;

use super::{
    Accounts, Client, Error, Options, Result,
    collaboration::field,
    discovery::{finish_page, render_page, url},
    pr::validate_oid,
    repo, select,
};

#[derive(Subcommand)]
pub enum Browse {
    /// List a directory at a Git revision, defaulting to the repository root.
    ReadDir {
        #[command(flatten)]
        source: Source,
        #[arg(short = 'L', long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(1..=200))]
        limit: u16,
        /// Continue the previous directory page with the same ref and path.
        #[arg(long, allow_hyphen_values = true)]
        cursor: Option<String>,
    },
    /// Write file bytes to stdout. Redirect output for binary files.
    ReadFile {
        #[command(flatten)]
        source: Source,
        /// Stream the stored file behind a pointer. Requires a full commit ID in --ref.
        #[arg(long, value_enum, requires = "revision")]
        content: Option<Content>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Content {
    Xet,
    Lfs,
}

#[derive(Args)]
pub struct Source {
    /// Repository-relative path. Omit for the root directory.
    path: Option<String>,
    /// Read a raw Git path using the hexadecimal bytes from read-dir.
    #[arg(long, conflicts_with = "path")]
    path_hex: Option<String>,
    /// Branch, tag or full commit ID.
    #[arg(long = "ref")]
    revision: Option<String>,
    /// Select [HOST/]OWNER/NAME instead of inferring a Git remote.
    #[arg(short = 'R', long)]
    repo: Option<String>,
}

impl Browse {
    pub(super) fn schema(&self) -> &'static str {
        match self {
            Self::ReadDir { .. } => "server.repo.read-dir",
            Self::ReadFile { .. } => "server.repo.read-file",
        }
    }

    pub(super) async fn run(
        &self,
        options: &Options,
        accounts: &Accounts,
    ) -> crate::core::error::Result<()> {
        let (source, content) = match self {
            Self::ReadDir { source, .. } => (source, None),
            Self::ReadFile { source, content } => {
                if options.json {
                    return Err(Error::Input("read-file emits raw bytes. Omit --json.").into());
                }
                if source.path.is_none() && source.path_hex.is_none() {
                    return Err(Error::Input("Specify a file path or --path-hex").into());
                }
                (source, *content)
            }
        };
        let mut params = source.params()?;
        let (host, name) = repo::resolve(
            accounts,
            options.hostname.as_deref(),
            None,
            source.repo.as_deref(),
        )
        .await?;
        let (host, login) = select(accounts, Some(&host))?;
        let client = Client::new(host, &login.token)?;
        let base = format!("/api/v3/crab/repos/{name}/browse");
        if let Some(content) = content {
            let oid = source
                .revision
                .as_deref()
                .ok_or(Error::Input("Specify --ref with a full Git commit ID"))?;
            validate_oid(oid)?;
            let mut hex = String::new();
            if let Some(path) = &source.path {
                hex.reserve(path.len() * 2);
                for byte in path.bytes() {
                    let _ = write!(hex, "{byte:02x}");
                }
                params.retain(|(key, _)| *key != "path");
                params.push(("path_hex", &hex));
            }
            let resource = match content {
                Content::Xet => "crab-content",
                Content::Lfs => "lfs-content",
            };
            let path = url(&format!("{base}/{resource}"), &params);
            return Ok(client.stored_content(&path).await?);
        }
        let Self::ReadDir { limit, cursor, .. } = self else {
            let path = url(&format!("{base}/blob"), &params);
            return Ok(client.blob(&path).await?);
        };
        let size = limit.to_string();
        params.push(("limit", &size));
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor));
        }
        let mut data = client.get(&url(&format!("{base}/tree"), &params)).await?;
        finish_page(&mut data, cursor.as_deref(), usize::from(*limit))?;
        let commit = field(&data, "commit")?;
        validate_oid(commit)?;
        if let Some(revision) = &source.revision
            && revision.len() == 40
            && revision.bytes().all(|b| b.is_ascii_hexdigit())
            && !commit.eq_ignore_ascii_case(revision)
        {
            return Err(Error::Invalid("The directory is from another commit").into());
        }
        validate_oid(field(&data, "directory_oid")?)?;
        for row in data["items"]
            .as_array()
            .ok_or(Error::Invalid("Missing directory entries"))?
        {
            field(row, "kind")?;
            field(row, "path_hex")?;
            field(row, "path")?;
            validate_oid(field(row, "oid")?)?;
        }
        options.print(self.schema(), &data, || render_page(&data))
    }
}

impl Source {
    fn params(&self) -> Result<Vec<(&'static str, &str)>> {
        let mut params = Vec::new();
        if let Some(path) = &self.path {
            if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
                return Err(Error::Input("Expected a repository-relative Git path"));
            }
            params.push(("path", path.as_str()));
        }
        if let Some(hex) = &self.path_hex {
            if hex.is_empty() || hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::Input("Expected hexadecimal Git path bytes"));
            }
            params.push(("path_hex", hex.as_str()));
        }
        if let Some(revision) = &self.revision {
            params.push(("rev", revision.as_str()));
        }
        Ok(params)
    }
}
