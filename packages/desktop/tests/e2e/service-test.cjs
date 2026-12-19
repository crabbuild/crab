// Only forked by Playwright. Test callbacks travel over the parent pipe,
// never through the renderer bridge or the distributed service.
// Keep the harness out of child daemons and watcher workers.
process.execArgv.length = 0;
const host = require(process.cwd() + "/dist-services/host.cjs");
const registrations = new Map();
const register = host.ipcMain.handle;
host.ipcMain.handle = (channel, handler) => {
  registrations.set(channel, handler);
  register(channel, (...args) => registrations.get(channel)(...args));
};
process.on("message", async ({ id, source, arg }) => {
  try {
    const callback = require("node:vm").runInThisContext("(" + source + ")");
    const value = await callback({ ...host, registrations }, arg);
    process.send({ id, value });
  } catch (error) {
    process.send({ id, error: error.stack });
  }
});
