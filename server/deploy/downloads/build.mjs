import { readFile, writeFile, mkdtemp, rm, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";

const [origin, destination] = process.argv.slice(2);
if (!origin || !destination) throw new Error("Usage: node build.mjs https://crab.example.com OUTPUT_DIRECTORY");
const url = new URL(origin);
if (url.protocol !== "https:" || url.port || url.pathname !== "/" || url.username || url.password || url.search || url.hash) throw new Error("Expected a bare HTTPS Crab origin on port 443");
await mkdir(destination, { recursive: true });
const staging = await mkdtemp(join(tmpdir(), "crab-download-edge-"));
try {
  const edge = await readFile(new URL("edge.mjs", import.meta.url), "utf8");
  await writeFile(join(staging, "edge.mjs"), edge);
  await writeFile(join(staging, "index.mjs"), `import { createHandler } from './edge.mjs';\nexport const handler = createHandler(${JSON.stringify(url.origin)});\n`);
  const archive = resolve(destination, "edge.zip");
  // zip updates existing archives; remove only this build's named artifact.
  await rm(archive, { force: true });
  execFileSync("zip", ["-q", "-X", archive, "edge.mjs", "index.mjs"], { cwd: staging });
  const sha256 = createHash("sha256").update(await readFile(archive)).digest("base64");
  await writeFile(resolve(destination, "edge.sha256"), sha256 + "\n");
  console.log(`Built ${archive}; deploy in us-east-1 with OriginHost=${url.hostname} and the recorded code SHA-256.`);
} finally {
  await rm(staging, { recursive: true, force: true });
}
