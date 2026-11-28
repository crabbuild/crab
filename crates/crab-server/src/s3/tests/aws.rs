//! Drives the real AWS CLI against the S3 listener:
//!
//! ```sh
//! cargo test -p crab-server --lib s3::tests::aws -- --ignored --nocapture
//! ```
//!
//! The CLI runs with an isolated home and configuration and path-style
//! addressing. It keeps its default 8 MB multipart threshold, so larger files
//! travel as multipart uploads and larger copies as UploadPartCopy.

use std::path::Path;

use super::{Key, create_key, serve};
use crate::test_support::http::Harness;

async fn aws(home: &Path, endpoint: &str, key: &Key, args: &[&str]) -> String {
    let output = tokio::process::Command::new("aws")
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("AWS_CONFIG_FILE", home.join("config"))
        .env("AWS_SHARED_CREDENTIALS_FILE", home.join("credentials"))
        .env("AWS_ACCESS_KEY_ID", &key.id)
        .env("AWS_SECRET_ACCESS_KEY", &key.secret)
        .env("AWS_ENDPOINT_URL", endpoint)
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .env("AWS_PAGER", "")
        .current_dir(home)
        .output()
        .await
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "aws {args:?} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the AWS CLI"]
async fn aws_cli_reads_and_writes_tenant_repositories() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    std::fs::write(
        home.join("config"),
        "[default]\nregion = us-east-1\ns3 =\n    addressing_style = path\n",
    )
    .unwrap();
    std::fs::write(home.join("credentials"), "").unwrap();
    let run = |args: &'static [&'static str]| aws(home, &s3.endpoint, &key, args);

    // A few megabytes travel as an aws-chunked upload with a checksum trailer.
    let content: Vec<u8> = (0..3 * 1024 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();
    std::fs::write(home.join("data.bin"), &content).unwrap();
    std::fs::create_dir(home.join("batch")).unwrap();
    for name in ["a.csv", "b.csv", "c.csv"] {
        std::fs::write(home.join("batch").join(name), format!("{name}\n")).unwrap();
    }

    assert!(run(&["s3", "ls"]).await.contains(" team"));
    run(&[
        "s3",
        "cp",
        "data.bin",
        "s3://team/private/data/data/data.bin",
    ])
    .await;
    assert!(
        run(&["s3", "ls", "s3://team/"])
            .await
            .contains("PRE private/")
    );
    assert!(
        run(&["s3", "ls", "s3://team/private/"])
            .await
            .contains("PRE data/")
    );
    let listed = run(&["s3", "ls", "--recursive", "s3://team/private/data/"]).await;
    assert!(
        listed.contains("3145728 private/data/data/data.bin"),
        "{listed}"
    );

    run(&[
        "s3",
        "cp",
        "s3://team/private/data/data/data.bin",
        "copy.bin",
    ])
    .await;
    assert_eq!(std::fs::read(home.join("copy.bin")).unwrap(), content);
    let head = run(&[
        "s3api",
        "head-object",
        "--bucket",
        "team",
        "--key",
        "private/data/data/data.bin",
    ])
    .await;
    assert!(head.contains("\"ContentLength\": 3145728"), "{head}");

    // Twenty megabytes travel as a three-part multipart upload.
    let large: Vec<u8> = (0..20 * 1024 * 1024)
        .map(|index| (index % 241) as u8)
        .collect();
    std::fs::write(home.join("large.bin"), &large).unwrap();
    run(&["s3", "cp", "large.bin", "s3://team/private/data/large.bin"]).await;
    // The CLI copies it with UploadPartCopy ranges into a new upload.
    run(&[
        "s3",
        "cp",
        "s3://team/private/data/large.bin",
        "s3://team/private/data/copy/large.bin",
    ])
    .await;
    run(&[
        "s3",
        "cp",
        "s3://team/private/data/copy/large.bin",
        "large-copy.bin",
    ])
    .await;
    assert_eq!(std::fs::read(home.join("large-copy.bin")).unwrap(), large);
    run(&["s3", "rm", "--recursive", "s3://team/private/data/copy/"]).await;
    run(&["s3", "rm", "s3://team/private/data/large.bin"]).await;

    run(&["s3", "sync", "batch", "s3://team/private/data/batch/"]).await;
    let listed = run(&["s3", "ls", "s3://team/private/data/batch/"]).await;
    for name in ["a.csv", "b.csv", "c.csv"] {
        assert!(listed.contains(name), "{listed}");
    }
    run(&["s3", "rm", "--recursive", "s3://team/private/data/batch/"]).await;
    let deleted = run(&[
        "s3api",
        "delete-objects",
        "--bucket",
        "team",
        "--delete",
        "{\"Objects\":[{\"Key\":\"private/data/data/data.bin\"}]}",
    ])
    .await;
    assert!(deleted.contains("private/data/data/data.bin"), "{deleted}");
    // Deleted LFS files keep their folders' tracking rules, as on the gateway.
    let listed = run(&[
        "s3api",
        "list-objects-v2",
        "--bucket",
        "team",
        "--prefix",
        "private/data/",
        "--query",
        "Contents[].Key",
        "--output",
        "text",
    ])
    .await;
    assert_eq!(
        listed.split_whitespace().collect::<Vec<_>>(),
        [
            "private/data/.gitattributes",
            "private/data/data/.gitattributes"
        ],
        "{listed}"
    );
    h.close().await;
}
