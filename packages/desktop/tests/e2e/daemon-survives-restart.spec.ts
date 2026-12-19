/**
 * End-to-end smoke test: daemon-typed terminal survives renderer restart.
 *
 * Steps:
 *   1. Launch the packaged Native Shell app.
 *   2. Spawn a daemon-typed terminal session via the IPC harness.
 *   3. Write a unique marker line into the session.
 *   4. Kill the renderer process (not the daemon).
 *   5. Relaunch the app.
 *   6. Assert the marker line appears in the reattached session (warm reattach).
 *
 * Platform: macOS and Linux only. Windows is tracked separately for v1.
 *
 * Prerequisites:
 *   - Run `npm run package` (or `npm run package:mac` / `npm run package:linux`)
 *     before executing this suite. The test reads the packaged binary path from
 *     the CRAB_PACKAGED_APP env var, or falls back to the platform default under
 *     `release/`.
 *   - The daemon entry must be present at
 *     `resources/dist-services/daemon/daemon-main.cjs` in the package.
 */

import { test, expect } from "@playwright/test";
import * as child_process from "node:child_process";
import * as fs from "node:fs";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";

// ---------------------------------------------------------------------------
// Platform guard — skip on Windows for v1
// ---------------------------------------------------------------------------

test.skip(
  process.platform === "win32",
  "Windows e2e smoke test is tracked separately for v1",
);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

import { nativeExecutable as resolvePackagedAppPath } from "./native-app";
import { daemonDirectory } from "../../services/daemon/daemon-sessions";
import { socketAddress } from "../../services/daemon/socket-address";

/** Wait until a Unix socket is accepting connections, up to `timeoutMs`. */
async function waitForSocket(socketPath: string, timeoutMs = 10_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const alive = await new Promise<boolean>((resolve) => {
      const sock = net.createConnection(socketPath);
      sock.once("connect", () => { sock.destroy(); resolve(true); });
      sock.once("error", () => resolve(false));
    });
    if (alive) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error(`Daemon socket not ready after ${timeoutMs} ms: ${socketPath}`);
}

interface LaunchResult {
  pid: number;
  kill: () => void;
}

/**
 * Launch the packaged Native Shell app in headless mode.
 *
 * We pass `--no-sandbox` for Linux CI and set `DISPLAY=:99` when Xvfb is
 * available. The app is launched with a dedicated `CRAB_WORKSPACE` so it
 * does not interfere with the developer's real workspace.
 */
function launchApp(appPath: string, workspaceDir: string): LaunchResult {
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    CRAB_WORKSPACE: workspaceDir,
    // Force daemon mode so the smoke test exercises the daemon path.
    CRAB_PTY_MODE: "daemon",
  };

  if (process.platform === "linux") {
    env.DISPLAY = process.env.DISPLAY ?? ":99";
  }

  const args = ["--user-data-dir=" + path.join(workspaceDir, "profile")];

  const proc = child_process.spawn(appPath, args, {
    env,
    detached: false,
    stdio: "ignore",
  });

  return {
    pid: proc.pid!,
    kill: () => {
      try {
        proc.kill("SIGTERM");
      } catch {
        // already dead
      }
    },
  };
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

test.describe("Daemon survives renderer restart (warm reattach)", () => {
  let workspaceDir: string;
  let appPath: string;

  test.beforeAll(() => {
    appPath = resolvePackagedAppPath();
    workspaceDir = fs.mkdtempSync(path.join(os.tmpdir(), "crab-e2e-"));
  });

  test.afterAll(() => {
    try {
      fs.rmSync(workspaceDir, { recursive: true, force: true });
    } catch {
      // best-effort cleanup
    }
  });

  test(
    "spawns a daemon terminal, kills the renderer, relaunches, and reattaches",
    async () => {
      // Allow up to 3 minutes for the full package + launch + reattach cycle.
      test.setTimeout(180_000);
      // -----------------------------------------------------------------------
      // Phase 1: First launch — spawn a daemon session and write a marker
      // -----------------------------------------------------------------------

      const marker = `crab-e2e-marker-${Date.now()}`;
      const resources = path.resolve(path.dirname(appPath), process.platform === "darwin" ? "../Resources" : "resources");
      const entry = path.join(resources, "dist-services/daemon/daemon-main.cjs");
      const socketDir = daemonDirectory(path.join(workspaceDir, "profile/daemon"), entry);
      const socketPath = socketAddress(path.join(socketDir, "daemon-v2.sock"));

      // Launch the app for the first time.
      const firstLaunch = launchApp(appPath, workspaceDir);

      // The session ID we'll use across both phases.
      const sessionId = `e2e-test-session-${Date.now()}`;

      try {
        // Wait for the daemon socket to appear — confirms the daemon started.
        await waitForSocket(socketPath, 30_000);

        // Connect to the daemon directly to spawn a session and write the marker.
        // We use the raw protocol so the test does not depend on the renderer UI.
        const { DaemonClient } = await import("../../services/daemon/daemon-client");

        // Collect session data so we can detect the marker.
        const receivedData: string[] = [];

        const client = new DaemonClient({
          socketDir,
          daemonEntryPath: entry,
          onSessionData: (id: string, data: string) => {
            if (id === sessionId) {
              receivedData.push(data);
            }
          },
          onSessionExit: () => {},
        });

        await client.ensureConnected();

        // Spawn a daemon session.
        const spawnResult = await client.request<{ isNew: boolean }>(
          "createOrAttach",
          {
            sessionId,
            cwd: workspaceDir,
            cols: 80,
            rows: 24,
            shellReadySupported: false,
          },
        );

        expect(spawnResult.isNew).toBe(true);

        // Give the shell a moment to start before sending input.
        await new Promise((r) => setTimeout(r, 1_000));

        // Write the marker line.
        await client.notify("write", { sessionId, data: `echo ${marker}\r` });

        // Wait for the marker to appear in the session output.
        const markerDeadline = Date.now() + 10_000;
        let markerSeen = false;
        while (Date.now() < markerDeadline) {
          if (receivedData.some((chunk) => chunk.includes(marker))) {
            markerSeen = true;
            break;
          }
          await new Promise((r) => setTimeout(r, 100));
        }
        expect(markerSeen, `Marker '${marker}' not seen in session output`).toBe(true);

        // Checkpoint the session so the snapshot is persisted before we kill
        // the renderer. The daemon keeps running.
        await client.notify("checkpoint", { sessionId });
        await new Promise((r) => setTimeout(r, 500));

        client.disconnect();
      } finally {
        // Kill the renderer (Native Shell main process). The daemon stays alive
        // because it is a detached child.
        firstLaunch.kill();
      }

      // Give the renderer a moment to exit.
      await new Promise((r) => setTimeout(r, 1_000));

      // -----------------------------------------------------------------------
      // Phase 2: Second launch — reattach and verify the marker is present
      // -----------------------------------------------------------------------

      const secondLaunch = launchApp(appPath, workspaceDir);

      try {
        // The daemon socket should still be alive (daemon survived).
        await waitForSocket(socketPath, 10_000);

        const { DaemonClient } = await import("../../services/daemon/daemon-client");

        const client2 = new DaemonClient({
          socketDir,
          daemonEntryPath: entry,
          onSessionData: () => {},
          onSessionExit: () => {},
        });

        await client2.ensureConnected();

        // Verify the session is still listed as alive.
        const sessions = await client2.request<Array<{ sessionId: string }>>(
          "listSessions",
        );
        const liveSession = sessions.find((s) => s.sessionId === sessionId);
        expect(liveSession, `Session '${sessionId}' not found in listSessions`).toBeDefined();

        // Reattach to the same session — isNew should be false.
        const reattachResult = await client2.request<{
          isNew: boolean;
          snapshot: { snapshotAnsi: string } | null;
        }>("createOrAttach", {
          sessionId,
          cwd: workspaceDir,
          cols: 80,
          rows: 24,
          shellReadySupported: false,
        });

        // Warm reattach: session was already running, so isNew is false.
        expect(reattachResult.isNew).toBe(false);

        // The snapshot returned on reattach should contain the marker line.
        expect(reattachResult.snapshot).not.toBeNull();
        expect(reattachResult.snapshot!.snapshotAnsi).toContain(marker);

        client2.disconnect();
      } finally {
        secondLaunch.kill();
      }
    },
  );
});
