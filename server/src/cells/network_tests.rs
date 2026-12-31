use super::*;
use serde_json::Value;
use std::process::Stdio;
use tokio::{net::TcpListener, process::Command};

fn endpoint(value: Value) -> Endpoint {
    serde_json::from_value(value).unwrap()
}

#[test]
fn an_approval_opens_only_named_servers() {
    for (value, valid) in [
        (json!({"host":"registry.npmjs.org"}), true),
        (
            json!({"host":"npm.example.com","port":8443,"address":"10.1.2.3"}),
            true,
        ),
        (json!({"host":"notgithub.com"}), true),
        (json!({"host":"localhost"}), false),
        (json!({"host":"10.1.2.3"}), false),
        (json!({"host":"*.npmjs.org"}), false),
        (json!({"host":"Registry.npmjs.org"}), false),
        (json!({"host":"registry.npmjs.org","port":0}), false),
        (json!({"host":"github.com"}), false),
        (json!({"host":"npm.pkg.github.com"}), false),
        (json!({"host":"raw.githubusercontent.com"}), false),
        (
            json!({"host":"npm.example.com","address":"127.0.0.1"}),
            false,
        ),
        (
            json!({"host":"npm.example.com","address":"169.254.169.254"}),
            false,
        ),
        (
            json!({"host":"npm.example.com","address":"::ffff:127.0.0.1"}),
            false,
        ),
    ] {
        assert_eq!(endpoint(value.clone()).valid(), valid, "{value}");
    }
}

struct Job {
    _proxy: tokio::process::Child,
    port: u16,
}

impl Job {
    // Runs the proxy of a sandbox as a child process beside a server that
    // answers for the approved names.
    async fn start(endpoints: Vec<Endpoint>) -> (Self, AbortOnDropHandle<()>) {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let mut proxy = Command::new("node")
            .args(["-e", include_str!("network.cjs"), &port.to_string(), "64"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut output = proxy.stdout.take().unwrap();
        let mut ready = [0; 24];
        output.read_exact(&mut ready).await.unwrap();
        let streams = tokio::io::join(
            Cursor::new(ready).chain(output),
            proxy.stdin.take().unwrap(),
        );
        let relay = AbortOnDropHandle::new(tokio::spawn(serve(streams, endpoints.into())));
        (
            Self {
                _proxy: proxy,
                port,
            },
            relay,
        )
    }

    async fn connect(&self, target: &str) -> (TcpStream, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n\r\n") {
            answer.push(stream.read_u8().await.unwrap());
        }
        (stream, String::from_utf8(answer).unwrap())
    }
}

fn client_hello(name: &str) -> Vec<u8> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let name = name.to_owned().try_into().unwrap();
    let mut client = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let mut bytes = Vec::new();
    client.write_tls(&mut bytes).unwrap();
    bytes
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_reaches_an_approved_server_and_nothing_else() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let echo = tokio::spawn(async move {
        loop {
            let (mut stream, _) = server.accept().await.unwrap();
            tokio::spawn(async move {
                let (mut read, mut write) = stream.split();
                tokio::io::copy(&mut read, &mut write).await.unwrap();
            });
        }
    });
    let approved = Endpoint {
        host: "npm.example.com".into(),
        port,
        address: Some([127, 0, 0, 1].into()),
    };
    let (job, relay) = Job::start(vec![approved]).await;

    let (mut stream, answer) = job.connect(&format!("npm.example.com:{port}")).await;
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    let mut sent = client_hello("npm.example.com");
    // More than all buffers and windows between the job and the server hold.
    sent.resize(8 << 20, 7);
    let (mut read, mut write) = stream.split();
    let mut received = Vec::new();
    let (wrote, _) = tokio::join!(
        async {
            write.write_all(&sent).await.unwrap();
            write.shutdown().await
        },
        async { read.read_to_end(&mut received).await.unwrap() }
    );
    wrote.unwrap();
    assert!(received == sent);

    // A connection that nobody reads must not hold up the others.
    let mut stalled = Vec::new();
    for _ in 0..4 {
        let (stream, _) = job.connect(&format!("npm.example.com:{port}")).await;
        let (read, mut write) = stream.into_split();
        let sent = sent.clone();
        let sending = tokio::spawn(async move { write.write_all(&sent).await });
        stalled.push((read, AbortOnDropHandle::new(sending)));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let connected = timeout(START, async {
        let (mut stream, _) = job.connect(&format!("npm.example.com:{port}")).await;
        let hello = client_hello("npm.example.com");
        stream.write_all(&hello).await.unwrap();
        stream.read_exact(&mut vec![0; hello.len()]).await.unwrap();
    });
    connected.await.unwrap();
    drop(stalled);

    // Another server at the same address, for example one of GitHub.
    let (mut stream, answer) = job.connect(&format!("npm.example.com:{port}")).await;
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    stream.write_all(&client_hello("github.com")).await.unwrap();
    assert_eq!(stream.read_to_end(&mut Vec::new()).await.unwrap_or(0), 0);

    for target in [
        format!("npm.example.com:{}", port ^ 1),
        format!("example.com:{port}"),
    ] {
        let (mut stream, answer) = job.connect(&target).await;
        assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
        let mut reason = String::new();
        stream.read_to_string(&mut reason).await.unwrap();
        assert_eq!(
            reason,
            format!("Crab: The approval of this workflow does not allow {target}.\n")
        );
    }

    // The end of the sandbox or of its lease ends every connection.
    let (mut stream, _) = job.connect(&format!("npm.example.com:{port}")).await;
    stream
        .write_all(&client_hello("npm.example.com"))
        .await
        .unwrap();
    stream.read_u8().await.unwrap();
    drop(relay);
    let mut rest = Vec::new();
    let closed = timeout(START, stream.read_to_end(&mut rest)).await;
    closed.unwrap().ok();
    echo.abort();
}
