const { readFile, access, writeFile } = require("node:fs/promises");
const path = require("node:path");
const { serializeToYaml } = require("builder-util");
const { getAppUpdatePublishConfiguration } = require("app-builder-lib/out/publish/PublishManager");

module.exports = async context => {
  // Builder's built-in writer skips directory-only macOS/Windows targets.
  // Use its resolver before signing so every package retains release-channel
  // and Windows publisher identity rules from the installer configuration.
  const config = await getAppUpdatePublishConfiguration(context.packager, null, context.arch, true);
  if (!config) throw new Error("Packaged Crab requires an auto-update provider.");
  const resources = context.packager.getResourcesDir(context.appOutDir);
  // The server renderer runs outside the main asar. Verify the packaged
  // entry points before signing so a missing resource fails the build.
  const directory = path.join(resources, "server-ui");
  const html = await readFile(path.join(directory, "index.html"), "utf8");
  for (const [, asset] of html.matchAll(/(?:src|href)="\/(assets\/[^"]+)"/g)) {
    await access(path.join(directory, asset));
  }
  await writeFile(path.join(resources, "app-update.yml"), serializeToYaml(config));
};
