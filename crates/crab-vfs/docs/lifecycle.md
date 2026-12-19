# Mount tasks and shutdown

An unmount request can arrive while a process still holds a file open.
The mount must keep serving reads and writes until the operating system
confirms detachment.

```mermaid
sequenceDiagram
    participant CLI
    participant NFS as NFS helper
    participant OS as Kernel
    CLI->>NFS: Request unmount
    NFS->>NFS: Stop refresh and new controls
    NFS->>OS: Request ordinary unmount
    opt Mount busy
        OS-->>NFS: Still attached
        Note over NFS: Keep serving file operations
        NFS->>OS: Retry unmount
    end
    OS-->>NFS: Detached
    NFS->>NFS: Drain requests and flush journal
    Note over CLI: Wait for exclusive cache access
```

The [NFS runtime](../src/nfs_mount.rs) owns serving and shutdown.
See [hydration tests](../src/hydration_tests.rs) for a smaller example
of a shutdown that waits for work already in progress.

## Task ownership

| Task | Handle owner | Completion boundary |
| --- | --- | --- |
| Hydration queue workers and read-window prefetch | `HydrationService`, retained by the mount owner | Await `shutdown()` after backend teardown; queued work is discarded and admitted prefetch finishes |
| Ordinary Git loads and promotion copies | `OdbReader`, retained by `VfsEngine` | `VfsEngine::shutdown_background()` closes admission and drains admitted blocking operations before cache ownership is released |
| Ref/snapshot refresh | Coordinator, foreground FUSE, daemon, or interactive NFS runtime | Cancel polling and await the task, including any admitted blocking Git/snapshot work |
| NFS control connections | NFS control server, joined by the mount runtime | Close engine mutation admission and drain controls before detach; keep status/shutdown live while busy, then stop idle reads and join handlers/replies |
| FUSE IPC connections | IPC server, joined by the coordinator/foreground owner | Stop idle reads and join accepted handlers and final replies before native/cache teardown; bound response writes without cancelling accepted mutations |
| FUSE native client and callbacks | Foreground, coordinator or daemon mount owner | Retry ordinary native unmount while retaining the background session; join callbacks only after confirmed detach |
| NFS data server, connection parsers and RPCs | NFS mount runtime and the scoped nfs3_server owner | Retry ordinary native unmount while retaining serving/cache ownership; after detachment request graceful transport shutdown and join every admitted RPC |

## Stop NFS requests

NFS shutdown requests stop refresh and new engine controls, while the installed
data service remains available until native detachment. Pipeline and daemon
hydration therefore use a separate lifetime from their shutdown-request token. A
busy mount retains cold reads, WRITE callbacks, status and cache exclusion;
ordinary unmount retries without forcing it.

Mount-event admission closes before RPC drain so a bounded MOUNT/UMOUNT
notification cannot retain that drain. The scoped `vendor/nfs3_server` patch
owns accepted connections, their parsers, RPC tasks and transaction cleanup;
`handle_forever` delegates to the same serving path. Transport shutdown stops
incomplete input and blocked replies, then waits for admitted filesystem
operations.

The final journal flush follows RPC/control drain, covering unstable writes
completed during teardown. Blocking Git/origin work may delay completion.

## Start the native mount

NFS completes preflight and owns a bound control listener before the native client
becomes visible. The serving owner uses that same binding, so announcing a mount
cannot race a later endpoint bind. Startup failure releases the prepared listener;
Unix socket cleanup retains its lease and preserves a replacement path.

The background NFS launcher retains its child until failed or cancelled startup
finishes cleanup. Cancellation covers the awaited readiness exchange, so a late
reply cannot admit the helper. Unix helpers use a separate process group; the
launcher forwards one shutdown signal instead of duplicating a terminal signal.

After ten seconds cleanup warns and keeps waiting for actual detach and drain.
Daemon/private mode qualification remains a separate gate.

Foreground FUSE delegation replaces the core CLI with its FUSE helper on Unix,
so the caller's PID remains the serving process. A PID-directed signal therefore
reaches that owner directly. FUSE teardown queries the native mount table,
performs ordinary unmount and joins its callback thread after detachment.

Busy clients and query failures retain serving/cache ownership; neither a grace
period nor auto-unmount socket closure proves completion. A new FUSE mount
refuses an occupied target instead of force-clearing it.

## Check the mount table

NFS and FUSE share a fallible, exact-path native mount-table query. Linux
compares decoded path bytes, including escaped and non-UTF-8 names. macOS uses
bounded `getfsstat(MNT_NOWAIT)` snapshots to avoid entering the filesystem being
drained; a truncated/racing query remains an error. NFS
preflight/control/startup propagate query failures, and serving owners retain
admission while state is uncertain.

Windows NFS query errors also propagate; native Windows ownership remains
unqualified. Daemon persisted-status reconstruction has a separate inherited
boolean probe and still needs error-aware status qualification.

## Confirm unmount and release the cache

The NFS helper reports its actual cache identity when accepting shutdown. CLI
unmount succeeds only after the kernel mount disappears and it acquires that
cache's exclusive lease. The CLI retains the lease through conditional registry
cleanup; a replacement owner at the same mountpoint is preserved.

Neither PID exit nor kernel detachment alone proves cache-backed work has
finished. NFS helpers do not write the FUSE PID file, so their live cleanup does
not remove it. Single and batch unmount propagate live-control failures.

A confirmed dead NFS helper is classified before any exchange and may use
stale-mount cleanup; uncertain live shutdown cannot authorize force termination
or a second operation.

## Detach FUSE callbacks

The foreground, coordinator and daemon FUSE paths share native detach/callback
join; their callers retain the engine and cache lease through that boundary.
Coordinator async teardown additionally drains engine work; synchronous Drop can
only request engine shutdown and remains a separate qualification gate. Native
FUSE admission requires a multi-thread Tokio runtime.

Cleanup uses `block_in_place` to hand off the worker while keeping session/cache
ownership on the caller's stack; busy mounts must not starve independent
controls. Cancellation during subsequent engine drain still requires
qualification. Native teardown queries target presence by path;
replacement-mount races still need identity-bound qualification.

## Platform limits

The current cache-lock helper enforces exclusivity on Unix. Its non-Unix branch
is still a no-op; Windows cache ownership and handoff require a real OS lock and
separate qualification. Linux/macOS lease proof does not cover that branch.

## Drain background work

The daemon starts hydration and refresh tasks only when installing them into a
successfully mounted runtime. Engine or backend setup failure therefore starts
no such workers. Native backend tasks have their own cleanup boundaries.

Background admission and task registration share a lock. Engine shutdown closes
Git and hydration admission and waits for both owners. Hydration shutdown also
cancels queue workers. Repeated or concurrent waits observe the same completion
boundary. Blocking Git fetches, hydration and writes can delay completion;
shutdown does not abort them. Synchronous cleanup can only request shutdown.

The coordinator warns after ten seconds of hydration shutdown and continues
waiting with mount/cache ownership intact. Refresh owners cancel polling and
join the task; aborting it could detach a blocking Git fetch. Daemon teardown
separately aborts and joins its watcher. Synchronous coordinator shutdown and
Drop request cancellation but cannot await completion; use the async path.

Remote-window requests own inflight claims through mutex admission and cache
publication. Cancellation releases the claim; queued readers retain the same
lock until the final claimant exits. Foreground request ownership and native
teardown still require backend proof.

## Control exchange ownership

The FUSE coordinator client reuses its connection only after a complete, valid
response, including an application error. One timeout covers request writes and
the response read. During I/O the exchange owns the connection; cancellation,
timeout, or a transport/parse failure closes it. Further sends return
`NotConnected`.

Reconnect explicitly and determine a mutation's outcome before deciding whether
to retry it. Connection setup/spawning has a separate policy.

Only a missing or refused connection triggers coordinator startup. The CLI
supplies its executable to the VFS client. Permission,
invalid-path, and other connection errors return their original cause. Clients
never unlink the socket path; stale cleanup belongs to the coordinator holding
the daemon lock. The startup retry budget does not bound an individual connect.

## NFS control deadlines

The mount runtime supervises the control server: a bind or listener failure
starts teardown and is returned after cleanup. Failure logs retain the prepared
endpoint identity with TCP authentication tokens redacted. Teardown closes
engine control admission, cancels future polling and idle connection reads, and
awaits accepted handlers without aborting their blocking work.

The data server remains available while admitted controls finish client
writeback. Final responses, including the shutdown acknowledgement, have a
ten-second write/flush deadline after dispatch; an operation itself may still
delay shutdown.

## Own the control endpoint

Unix preflight and the serving control owner hold the same exclusive endpoint
lease. Preflight removes a stale socket only after a missing/refused connection;
the server never unlinks an endpoint before binding. Teardown retains the lease
through connection drain and removes only the socket device/inode it bound.

The owner explicitly unlocks after cleanup, so an unrelated forked child
retaining the file description cannot delay the next owner. Closing the
descriptor alone does not establish this handoff. The zero-byte `.sock.lock`
file remains intentionally: unlinking it could let a replacement bypass a
process holding the previous inode.

A live lease makes preflight fail even while its server is draining. Other
endpoint connection errors propagate without stale cleanup.

## Time out a control call

Each control call owns a fresh socket. Its timeout covers connection setup,
request writes, and the response read: ten seconds normally, thirty minutes for
commit. TCP and Unix sockets share the same JSON exchange. Timeout or caller
cancellation drops the socket; the client does not retry a mutation whose result
is unknown.

A timeout does not prove that the helper stopped an admitted commit.

These are asynchronous I/O deadlines, not CPU preemption or a deadline for the
native OS mount command. Regressions live in the flat siblings
`nfs_control_connection_tests.rs` and `nfs_mount_control_tests.rs`, alongside
the existing client exchange tests in `nfs_control::tests`.

[Back to `crab-vfs`](../README.md)
