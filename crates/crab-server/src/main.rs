// `main` awaits the whole server lifecycle, so this crate computes the same
// deep async layouts as the library and needs the library's limit.
#![recursion_limit = "256"]

mod cli;
mod sql_worker;

// Cellar's pressure accounting and reclamation use jemalloc; without this,
// those controls observe a different heap from the application's Rust data.
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

// A supervisor may retry only an explicit loss of node authority. Ordinary
// startup failures, signals and incomplete drains keep their usual status.
const FENCED: u8 = 75;

fn main() -> crab_server::Result<std::process::ExitCode> {
    // The child reads only the private pipe protocol. Never initialize server
    // configuration, peer credentials or the multithreaded runtime here.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--sql-worker")) {
        return Ok(sql_worker::main());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--actions-guard")) {
        return Ok(crab_server::actions_guard());
    }
    // Native Git publication can exceed Tokio's default worker stack. Keep
    // valid pushes from aborting the process, including in unoptimized builds.
    const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(WORKER_STACK_BYTES)
        .enable_all()
        .build()?;
    match runtime.block_on(cli::run()) {
        Err(crab_server::Error::CellStopped(cellule::sdk::NodeOutcome::Fenced {
            code,
            reason,
        })) => {
            tracing::error!(code, ?reason, "Cellar fenced the serving process");
            Ok(std::process::ExitCode::from(FENCED))
        }
        result => result.map(|()| std::process::ExitCode::SUCCESS),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn memory_pressure_tracks_application_allocations() {
        // SDK statistics cover the process. Parallel CLI fixtures can free
        // memory between snapshots, so this probe needs its own process.
        let Some(receipt) = std::env::var_os("CRAB_ALLOCATOR_PROBE_RECEIPT") else {
            let directory = tempfile::tempdir().unwrap();
            let receipt = directory.path().join("allocation");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::memory_pressure_tracks_application_allocations",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("CRAB_ALLOCATOR_PROBE_RECEIPT", &receipt)
                .output()
                .unwrap();
            assert!(
                output.status.success() && receipt.is_file(),
                "isolated allocator probe failed: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let before = cellule::memory::allocator_stats().unwrap().allocated_bytes;
        let buffer = std::hint::black_box(vec![0_u8; 2 * 1024 * 1024]);
        let after = cellule::memory::allocator_stats().unwrap().allocated_bytes;
        std::hint::black_box(&buffer);
        let allocated = after.saturating_sub(before);
        assert!(
            allocated >= buffer.len() as u64,
            "SDK observed {allocated} bytes of a {}-byte allocation",
            buffer.len()
        );
        std::fs::write(receipt, b"tracked").unwrap();
    }
}
