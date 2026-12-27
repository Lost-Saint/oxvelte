import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

const { version } = JSON.parse(readFileSync("npm/package.json", "utf8"));
const manifestPath = "Cargo.toml";
const manifest = readFileSync(manifestPath, "utf8");
const packageVersion = /(^\[package\][^\S\r\n]*\r?\n(?:(?!\[)[^\n]*\n)*?version = )"([^"]+)"/m;
const match = manifest.match(packageVersion);

if (!match) {
  throw new Error("Could not find the root package version in Cargo.toml");
}

if (process.argv.includes("--check")) {
  if (match[2] !== version) {
    throw new Error(`Cargo version ${match[2]} differs from npm version ${version}`);
  }
} else if (match[2] !== version) {
  writeFileSync(manifestPath, manifest.replace(packageVersion, (_, prefix) => `${prefix}"${version}"`));
  execFileSync("cargo", ["update", "--workspace"], { stdio: "inherit" });
}
