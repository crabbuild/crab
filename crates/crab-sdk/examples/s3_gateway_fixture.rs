use std::path::{Path, PathBuf};

use crab_sdk::local::{CloneOptions, Options as LocalOptions, PushOptions, PushOutcome, Tools};
use crab_sdk::operation::{Options as OperationOptions, ReadLimits};
use crab_sdk::remote::EntryMode;
use crab_sdk::remote::write::{CommitIdentity, CommitOptions, FileEdit, MutationOutcome};
use crab_sdk::storage::{ContentCache, DirectStoreOptions};
use crab_sdk::{Client, GitPath, RepositoryLocator, Revision};

const LISTING_OBJECTS: usize = 10_000;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args_os()
        .skip(1)
        .map(|value| {
            value.into_string().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "arguments must be UTF-8")
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let [
        bucket,
        repository,
        scratch,
        large,
        pointer,
        listing,
        git,
        crab,
    ] = args.as_slice()
    else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "usage: s3_gateway_fixture BUCKET REPOSITORY SCRATCH LARGE_FILE POINTER_FILE LISTING_DIRECTORY GIT_BINARY CRAB_BINARY",
        )
        .into());
    };
    let scratch = absolute_directory(scratch, "SCRATCH")?;
    let large = PathBuf::from(large);
    let pointer = PathBuf::from(pointer);
    let listing = PathBuf::from(listing);
    if !large.is_absolute() || !large.is_file() || !pointer.is_absolute() || !listing.is_absolute()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "fixture input and output paths must be absolute",
        )
        .into());
    }

    let cache = scratch.join("content-cache");
    let client = Client::builder()
        .direct_store(DirectStoreOptions::s3_from_env(bucket)?)
        .content_cache(ContentCache::new(&cache, 512 * 1024 * 1024)?)
        .local(LocalOptions::new(Tools::new(git, crab)?))
        .build()?;
    let result = publish(
        &client,
        RepositoryLocator::new(repository)?,
        &scratch,
        &large,
        &pointer,
        &listing,
        Path::new(git),
    )
    .await;
    let close = client.close().await;
    match (result, close) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error.into()),
        (Err(error), Err(close)) => Err(format!("{error}; client close failed: {close}").into()),
    }
}

async fn publish(
    client: &Client,
    locator: RepositoryLocator,
    scratch: &Path,
    large: &Path,
    pointer: &Path,
    listing: &Path,
    git: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let operation = OperationOptions::default().with_limits(ReadLimits {
        max_logical_objects: 100_000,
        max_storage_requests: 100_000,
        ..ReadLimits::default()
    })?;
    client
        .initialize_remote(locator.clone(), "refs/heads/main")
        .await?;
    let identity = CommitIdentity::new(
        "S3 gateway qualification",
        "qualification@example.invalid",
        1_700_000_000,
        0,
    )?;
    let large_size = tokio::fs::metadata(large).await?.len();
    let repository = client
        .open(crab_sdk::OpenOptions::remote(locator.clone()))
        .await?;
    if !repository.remote()?.refs().await?.entries().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "repository must have no refs",
        )
        .into());
    }
    let initial = repository
        .remote()?
        .prepare_commit(
            CommitOptions::initial(
                "refs/heads/main",
                identity.clone(),
                identity.clone(),
                b"add Xet range qualification fixture\n".to_vec(),
            )?,
            vec![FileEdit::hydrated(
                GitPath::new("qualification/xet-large.bin")?,
                EntryMode::Regular,
                large_size,
                tokio::fs::File::open(large).await?,
            )?],
            scratch.to_owned(),
        )
        .with_options(operation.clone())
        .await?;
    let first = initial
        .commit_id()
        .ok_or("prepared commit has no identity")?;
    committed(initial.execute().with_options(operation.clone()).await?)?;

    let repository = client
        .open(crab_sdk::OpenOptions::remote(locator.clone()))
        .await?;
    let snapshot = repository
        .remote()?
        .snapshot(Revision::commit(first))
        .await?;
    let pointer_bytes = snapshot
        .read_blob(GitPath::new("qualification/xet-large.bin")?)
        .await?;
    if !pointer_bytes.starts_with(b"version https://crab.build/spec/v1\n") {
        return Err("SDK did not commit a Crab pointer for the large fixture".into());
    }
    if let Some(parent) = pointer.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(pointer, &pointer_bytes)?;
    write_listing_files(listing, &pointer_bytes)?;

    // These aliases retain the already authenticated native blob identity.
    // FileEdit::git would instead assert literal intent and must reject that OID.
    let workspace = tempfile::tempdir_in(scratch)?;
    let repository = client
        .clone_local(
            locator,
            workspace.path().join("repository"),
            CloneOptions::default().lazy(),
        )
        .with_options(operation.clone())
        .await?;
    let local = repository.local()?;
    let qualification = local.path().join("qualification");
    if std::fs::read(qualification.join("xet-large.bin"))? != pointer_bytes {
        return Err("lazy clone changed the authenticated native pointer".into());
    }
    std::fs::write(qualification.join("xet-duplicate.bin"), &pointer_bytes)?;
    write_listing_files(&qualification.join("listing"), &pointer_bytes)?;
    git_command(git, local.path(), &["add", "--", "qualification"])?;
    git_command(
        git,
        local.path(),
        &["commit", "-m", "add projected Xet listing fixtures"],
    )?;
    let prepared = local
        .prepare_push(PushOptions::current_branch().with_destination("refs/heads/main")?)
        .with_options(operation.clone())
        .await?;
    if !matches!(
        prepared.execute().with_options(operation).await?,
        PushOutcome::Committed { .. }
    ) {
        return Err("native alias publication was not committed".into());
    }
    Ok(())
}

fn git_command(git: &Path, root: &Path, arguments: &[&str]) -> std::io::Result<()> {
    let output = std::process::Command::new(git)
        .current_dir(root)
        .args([
            "-c",
            "user.name=S3 gateway qualification",
            "-c",
            "user.email=qualification@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(arguments)
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(())
}

fn write_listing_files(root: &Path, pointer: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    for index in 0..LISTING_OBJECTS {
        std::fs::write(root.join(format!("flat-{index:05}.pointer")), pointer)?;
    }
    for group in ["group-a", "group-b"] {
        let directory = root.join(group);
        std::fs::create_dir_all(&directory)?;
        for index in 0..16 {
            std::fs::write(directory.join(format!("item-{index:02}.pointer")), pointer)?;
        }
    }
    Ok(())
}

fn absolute_directory(value: &str, label: &str) -> Result<PathBuf, std::io::Error> {
    let path = PathBuf::from(value);
    if path.is_absolute() && path.is_dir() {
        return Ok(path);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("{label} must be an existing absolute directory"),
    ))
}

fn committed(outcome: MutationOutcome) -> Result<(), Box<dyn std::error::Error>> {
    match outcome {
        MutationOutcome::Committed { .. } => Ok(()),
        MutationOutcome::Rejected { reasons } => Err(format!(
            "mutation rejected: {}",
            reasons
                .first()
                .map(|reason| reason.error().to_string())
                .unwrap_or_else(|| "no reason".to_owned())
        )
        .into()),
        MutationOutcome::Indeterminate { recovery } => Err(format!(
            "mutation outcome is indeterminate; retain plan {}",
            recovery.plan_id()
        )
        .into()),
        _ => Err("SDK returned an unsupported mutation outcome".into()),
    }
}
