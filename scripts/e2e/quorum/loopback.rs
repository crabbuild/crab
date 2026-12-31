// The stock lab uses a separate container per node. Reserve six ports per node
// for HTTP, peer forwarding, admin, Raft control, replication and queries.
fn socket(node: u8, port: u16) -> Result<String> {
    let base: u16 = std::env::var("PORT_BASE")?.parse()?;
    let offset = match port {
        8080..=8082 => port - 8080,
        9100..=9102 => port - 9100 + 3,
        _ => return Err(std::io::Error::other("unknown fixture port").into()),
    };
    let local = base + u16::from(node) * 10 + offset;
    Ok(format!("127.0.0.1:{local}"))
}

fn main() -> Result<()> {
    if std::env::var("CELLULE_PERF_DURABILITY")? == "fleet" {
        return embedded::run(primitive_app::graph()?, |_| {
            primitive_app::application(false)
        });
    }
    tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_ansi(false)
        .init();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(primitive_raft::run())
}
