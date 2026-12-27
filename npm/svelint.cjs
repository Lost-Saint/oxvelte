#!/usr/bin/env node
const { spawnSync } = require("node:child_process");
const { constants } = require("node:os");

const platform = `${process.platform}-${process.arch}`;
const packageName = `@lost-saint/svelint-${platform}`;

if (!Object.hasOwn(require("./platforms.cjs"), platform)
    || (process.platform === "linux" && !process.report.getReport().header.glibcVersionRuntime)) {
  console.error(`svelint: no prebuilt executable for ${platform} on this system. See the source installation instructions.`);
  process.exit(1);
}

const filename = process.platform === "win32" ? "svelint.exe" : "svelint";
let executable;
try {
  executable = require.resolve(`${packageName}/${filename}`);
} catch (error) {
  if (error.code !== "MODULE_NOT_FOUND") throw error;
  console.error(`svelint: missing ${packageName}. Reinstall with optional dependencies enabled.`);
  process.exit(1);
}

const result = spawnSync(executable, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`svelint: could not start the executable: ${result.error.message}`);
  process.exit(1);
}
process.exitCode = result.status ?? 128 + constants.signals[result.signal];
