# Security Model

The system WebView has no Node APIs. Native Shell starts a separate
service with a private stdin pipe. The service binds to IPv4 loopback,
issues a single-use page URL and checks the WebSocket origin, host and
per-page token. Reload rotates the URL and revokes the previous connection.
The [bridge](../../services/preload.ts) exposes the renderer API. The
service validates requests at the registered handlers. Only bundled assets
are served from disk. Repository media uses separate handles.

## Credential Management

### Forge Tokens (GitHub, GitLab, etc.)

- Stored in the OS keychain (macOS Keychain, Windows Credential
  Manager, Linux Secret Service)
- Never written to disk in plaintext
- Never logged or included in crash dumps
- Accessed via `services/keychain.ts` using the platform credential store

### AWS/Cloud Credentials

- Inherited from the user's environment (AWS_PROFILE, config files)
- The agent reads `~/.aws/config` and `~/.aws/credentials` as needed
- Credentials are never cached in the agent's memory beyond the
  lifetime of a single operation

### Repository Secrets

- `.env` files are never read by the desktop app
- The agent does not parse or forward environment secrets
- Git credential helpers are invoked by the CLI, not the agent

## Agent Process Isolation

The Rust agent runs as a separate process with:
- No network access except through the crab CLI (which handles its
  own TLS and auth)
- No GUI access
- stdin/stdout only communication with the main process
- Crash isolation — a panic in the agent doesn't crash the UI

## Input Validation

### Renderer → Main

- Method names checked against whitelist
- Parameters are JSON-serialized (no prototype pollution)
- File paths are validated before forwarding to agent

### Main → Agent

- JSON-RPC framing validated by `rpc.rs`
- Method dispatch uses explicit match arms (no dynamic dispatch)
- Parameters deserialized into typed structs with `serde`
- Invalid params return error code -32602

### Agent → Filesystem

- Path traversal prevented by resolving against the repo root
- Symlinks followed only within the repo boundary
- File operations use the repo's working directory as the root

## Code Signing

Production builds are code-signed:
- macOS: Apple Developer ID + notarization
- Windows: Authenticode signing
- [Desktop updates](../native-build.md#desktop-updates) on all platforms
  require a signed checksum list verified with the bundled Ed25519 public key.
  The service selects a fixed GitHub repository and platform-specific filename.
  The renderer cannot supply a URL, executable or download path.

## Content Security Policy

[The transport](../../native-shell/transport.mjs) sets a per-page script
nonce and allows bundled scripts and WebAssembly. It rejects framing and
form submission. Media responses use a separate sandbox policy.

## Threat Model

| Threat | Mitigation |
|--------|-----------|
| Malicious repo content | Agent validates all pointer/xorb data; renderer never executes repo content |
| IPC injection | Whitelist + typed params; no eval or dynamic dispatch |
| Credential theft | OS keychain; never in localStorage or logs |
| Supply chain | Pinned dependencies; signed macOS and Windows installers |
| Local privilege escalation | Renderer sandboxed; agent has no elevated privileges |
| Crash data leakage | Crash dumps exclude credentials; stderr ring buffer capped |
