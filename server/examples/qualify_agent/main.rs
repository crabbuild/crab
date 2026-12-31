//! Loopback-only Pi / Cellar qualification. No production server routes.
use clap::Parser;
use gateway::Gateway;
use owner::{Command, Journal, Request};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    time::timeout,
};
use uuid::Uuid;

mod gateway;
mod owner;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("probe I/O failed")]
    Io(#[from] io::Error),
    #[error("invalid probe message")]
    Json(#[from] serde_json::Error),
    #[error("probe request failed")]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Invalid(&'static str),
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Parser)]
struct Probe {
    #[arg(long)]
    owner_port: u16,
    #[arg(long)]
    session: Uuid,
    #[arg(long)]
    worker: PathBuf,
    #[arg(long)]
    node: PathBuf,
    #[arg(long, conflicts_with = "live", required_unless_present = "live")]
    fixture_port: Option<u16>,
    #[arg(long)]
    live: bool,
    #[arg(long)]
    pause: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    v: u8,
    attempt: Uuid,
    seq: usize,
    #[serde(rename = "type")]
    kind: String,
    data: Value,
}

async fn line(reader: &mut (impl AsyncBufRead + Unpin), limit: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Err(Error::Invalid("truncated stream"));
        }
        let newline = chunk.iter().position(|b| *b == b'\n');
        let n = newline.unwrap_or(chunk.len());
        if bytes.len() + n >= limit {
            return Err(Error::Invalid("frame limit exceeded"));
        }
        bytes.extend_from_slice(&chunk[..n]);
        reader.consume(n + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(bytes);
        }
    }
}

struct Supervisor {
    client: reqwest::Client,
    url: String,
    gateway: Gateway,
    pause: Option<String>,
    wire: Wire,
    output: BufReader<ChildStdout>,
}

struct Wire {
    attempt: Uuid,
    input: ChildStdin,
}

impl Wire {
    async fn send(&mut self, seq: usize, kind: &str, data: Value) -> Result<()> {
        let frame = json!({"v":1,"seq":seq,"attempt":self.attempt,"type":kind,"data":data});
        let mut bytes = serde_json::to_vec(&frame)?;
        bytes.push(b'\n');
        if bytes.len() > 1024 * 1024 {
            return Err(Error::Invalid("frame limit exceeded"));
        }
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }
}

impl Supervisor {
    async fn checkpoint(&mut self, name: &str, position: usize) -> Result<()> {
        let point = format!("{name}-{position}");
        if self.pause.as_ref() == Some(&point) {
            println!("paused {point}");
            // The worker must wait for our acknowledgement, even if storage
            // takes arbitrarily long. EOF here also detects a killed worker.
            loop {
                tokio::select! {
                    chunk = self.output.fill_buf() => {
                        return Err(if chunk?.is_empty() {
                            Error::Invalid("worker stopped")
                        } else {
                            Error::Invalid("worker advanced through a blocked checkpoint")
                        });
                    }
                    // Only the fault harness pauses. Detect an owner kill
                    // without writing to the suspended journal.
                    () = tokio::time::sleep(Duration::from_secs(1)) => {
                        self.client.get(&self.url).send().await?.error_for_status()?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn save(&self, position: usize, digest: &str, command: Command) -> Result<Journal> {
        let request = Request {
            position,
            digest: digest.into(),
            command,
        };
        Ok(self
            .client
            .post(&self.url)
            .json(&request)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn run(&mut self) -> Result<()> {
        let mut journal: Journal = self
            .client
            .get(&self.url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        self.wire
            .send(0, "start", json!({"model":self.gateway.model()}))
            .await?;
        for (position, kind) in [
            "model.request",
            "tool.call",
            "model.request",
            "tool.call",
            "model.request",
            "finish",
        ]
        .into_iter()
        .enumerate()
        {
            let seq = position + 1;
            let frame: Frame = serde_json::from_slice(&line(&mut self.output, 1024 * 1024).await?)?;
            if frame.v != 1
                || frame.attempt != self.wire.attempt
                || frame.seq != seq
                || frame.kind != kind
            {
                return Err(Error::Invalid(
                    "invalid protocol version, attempt, sequence or operation",
                ));
            }
            // Hash the exact provider payload, including generation parameters,
            // while keeping the new attempt ID out of the replay identity.
            let data = if kind == "model.request" {
                self.gateway.payload(position, &frame.data)?
            } else {
                frame.data
            };
            let digest = blake3::hash(&serde_json::to_vec(&(frame.v, kind, &data))?)
                .to_hex()
                .to_string();
            if let Some(saved) = journal.receipts.get(position) {
                if saved.digest != digest {
                    return Err(Error::Invalid("request diverged on replay"));
                }
            } else {
                let command = match kind {
                    "model.request" => {
                        if self
                            .gateway
                            .needs_reservation(journal.pending.as_deref(), &digest)?
                        {
                            self.checkpoint("reserve-before", position).await?;
                            self.save(position, &digest, Command::Reserve).await?;
                            self.checkpoint("reserve-after", position).await?;
                        }
                        let response = self
                            .gateway
                            .request(&self.client, position, &data, async |part| {
                                self.wire
                                    .send(seq, "model.delta", Value::String(part.to_owned()))
                                    .await?;
                                println!("delta {}", part.len());
                                Ok(())
                            })
                            .await?;
                        Command::Decision { response }
                    }
                    "tool.call" => Command::Tool { call: data },
                    _ => Command::Finish { answer: data },
                };
                self.checkpoint("before", position).await?;
                journal = self.save(position, &digest, command).await?;
                self.checkpoint("after", position).await?;
            }
            let result = &journal
                .receipts
                .get(position)
                .ok_or(Error::Invalid("missing receipt"))?
                .result;
            match kind {
                "model.request" => {
                    self.wire
                        .send(seq, "model.complete", result.clone())
                        .await?
                }
                "tool.call" => {
                    self.wire
                        .send(
                            seq,
                            "tool.result",
                            Value::String(serde_json::to_string(result)?),
                        )
                        .await?
                }
                _ => {
                    self.wire.send(seq, "finished", Value::Null).await?;
                    println!("completed {}", journal.version);
                }
            }
        }
        Ok(())
    }
}

async fn supervise(probe: Probe) -> Result<()> {
    let work = tempfile::tempdir()?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut child = tokio::process::Command::new(probe.node)
        .arg(probe.worker)
        .current_dir(work.path())
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    println!(
        "worker {}",
        child.id().ok_or(Error::Invalid("missing worker process"))?
    );
    let mut supervisor = Supervisor {
        client,
        url: format!("http://127.0.0.1:{}/{}", probe.owner_port, probe.session),
        gateway: match (probe.live, probe.fixture_port) {
            (true, None) => Gateway::Live,
            (false, Some(port)) => Gateway::Fixture(port),
            _ => return Err(Error::Invalid("select exactly one provider")),
        },
        pause: probe.pause,
        wire: Wire {
            attempt: Uuid::now_v7(),
            input: child.stdin.take().ok_or(Error::Invalid("missing stdin"))?,
        },
        output: BufReader::new(
            child
                .stdout
                .take()
                .ok_or(Error::Invalid("missing stdout"))?,
        ),
    };
    let result = tokio::select! {
        result=timeout(Duration::from_secs(120),supervisor.run())=>result.unwrap_or(Err(Error::Invalid("attempt deadline exceeded"))),
        signal=tokio::signal::ctrl_c()=>{signal?;Err(Error::Invalid("cancelled"))}
    };
    drop(supervisor);
    if result.is_err() {
        child.kill().await?;
    }
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .map_err(|_| Error::Invalid("worker failed to exit"))??;
    result?;
    if !status.success() {
        return Err(Error::Invalid("worker failed"));
    }
    Ok(())
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Host reads its own CLI flags. Only the harness's disposable loopback
    // listeners are allowed to serve the unauthenticated synthetic journal.
    if std::env::args().skip(1).eq([
        "--listen",
        "127.0.0.1:0",
        "--internal-listen",
        "127.0.0.1:0",
    ]) {
        return owner::run();
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(supervise(Probe::parse()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_truncated_and_oversized_frames() {
        for mut bytes in [b"abc".as_slice(), b"abcd\n"] {
            assert!(line(&mut bytes, 4).await.is_err());
        }
    }
}
