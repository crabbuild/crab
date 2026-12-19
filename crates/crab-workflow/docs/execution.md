# Stage inputs, retries and scheduling

[Back to crab-workflow](../README.md)

## URL dependency digests

Pinned URL dependencies use `b3:` followed by 64 ASCII hexadecimal characters:

```yaml
deps:
  - url:
      url: https://example.com/data.bin
      digest: b3:abababababababababababababababababababababababababababababababab
```

- Invalid pinned digests return a configuration error before network access.
- Unpinned dependencies read and hash content unless a validated external hash
  index entry has a matching strong validator, size, and credential scope.
- Digest parsing accepts upper- and lowercase hex; non-ASCII text in the
  hex field is rejected without byte-boundary panics.

## Retry policy

Retry policy counts the initial execution in `max_attempts`. Configure both
delay fields when retries should wait: their defaults are zero, and
`max_backoff` caps even the first delay.
Parsing rejects zero attempt budgets and negative or non-finite multipliers
in both stage policies and defaults, before execution can schedule a retry.

```yaml
stages:
  download:
    cmd: "python download.py"
    retry:
      max_attempts: 4
      initial_backoff: "500ms"
      max_backoff: "2s"
      backoff_multiplier: 2
      on_exit_codes: [1]
```

Four consecutive failures with exit code 1 produce three retry delays:
`500ms → 1s → 2s`. `retry::should_retry` only decides eligibility and delay;
the product retry loop owns waiting, output cleanup, and journal transitions.

## Scheduler ownership

`DagScheduler::new` owns pre-committed stage admission. Skipped producers
satisfy dependency counts, and excluded consumers never re-enter the ready
queue. Callers do not seed skips through completion callbacks. Only dispatched
stages release reserved resources; frozen and conditionally skipped stages own
no reservation. Default failure policy stops admission, reports pending stages
as not started, and drains in-flight results before returning.

Await `SchedulerLock::acquire` inside a Tokio runtime. Contention backoff yields
to other futures, and dropping the acquisition future cancels waiting. Individual
filesystem attempts and PID writes remain synchronous; `try_acquire` makes one
attempt and reports contention without a timer.

The caller chooses the timeout and retains the guard for the protected work.
Execution and `--cache-only` replay both acquire it: replay can publish
outputs even though it does not execute a command or create a journal.

| Resource | Contract |
| --- | --- |
| Advisory lock | Establishes exclusive scheduler ownership. |
| `.lock` file | Retained after release so waiters use the same inode. |
| PID diagnostic | Best-effort holder information, not ownership proof. |
| Windows `.lock.pid` | Readable sidecar, removed before releasing the lock. |

Orphan cleanup recognizes only `.crab.tmp.<UUID>` sidecars. Callers must supply
active run IDs or hold scheduler ownership before sweeping with an empty list.
An inline run that cannot acquire the lock must leave the holder's sidecars
untouched; malformed sidecar-like names remain ordinary user files.
