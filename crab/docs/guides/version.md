# crab version

Capture the version and revision when reporting a CLI issue.

## Synopsis

```sh
crab version
```

## Output

The first line contains the Crab version and Git revision. The second
shows when the binary was built. For configuration issues, include
reviewed output from `crab env`.

## Related Commands

- [`crab env`](env.md) — full diagnostic environment information.
- [`crab doctor`](doctor.md) — comprehensive health check.

## JSON Output

Supports `--json`. Includes the schema registry listing all supported schema
names and versions.

```bash
crab version --json
```

```json
{
  "schema": "version",
  "version": "1.0",
  "timestamp": "2026-04-24T18:32:17.123Z",
  "data": {
    "crab_version": "0.15.0",
    "git_sha": "abc1234",
    "build_timestamp": "2026-04-24T12:00:00Z",
    "schemas": {
      "add": "1.0",
      "du": "1.1",
      "hydrate": "1.0",
      "status": "1.0"
    }
  }
}
```

See [Structured Output](structured-output.md) for envelope details and error handling.
