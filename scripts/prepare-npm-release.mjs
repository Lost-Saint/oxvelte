import { chmodSync, copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import platforms from "../npm/platforms.cjs";

const [operation, platform, binaryPath] = process.argv.slice(2);
const { name, version, description, license, repository } = JSON.parse(readFileSync("npm/package.json", "utf8"));

switch (operation) {
  case "matrix": {
    const include = Object.entries(platforms).map(([platform, { runner, target }]) => ({
      platform, runner, target,
    }));
    console.log(JSON.stringify({ include }));
    break;
  }
  case "notes": {
    const changelog = readFileSync("npm/CHANGELOG.md", "utf8");
    const sections = changelog.split(/^## /m).slice(1);
    const section = sections.find((entry) => entry.split("\n", 1)[0].trim() === version);
    const notes = section?.split("\n").slice(1).join("\n").trim();
    if (!notes) {
      throw new Error(`npm/CHANGELOG.md has no release notes for ${version}`);
    }
    console.log(notes);
    break;
  }
  case "stage": {
    if (!Object.hasOwn(platforms, platform) || !binaryPath) {
      throw new Error("Usage: prepare-npm-release.mjs stage <platform> <binary>");
    }

    const { os, cpu, libc } = platforms[platform];
    const filename = os === "win32" ? "svelint.exe" : "svelint";
    const nativeDir = "dist/npm/native";
    const wrapperDir = "dist/npm/wrapper";
    mkdirSync(nativeDir, { recursive: true });
    mkdirSync(wrapperDir, { recursive: true });

    const nativePath = join(nativeDir, filename);
    copyFileSync(binaryPath, nativePath);
    chmodSync(nativePath, 0o755);
    copyFileSync("THIRD_PARTY_NOTICES", join(nativeDir, "THIRD_PARTY_NOTICES"));
    writeFileSync(join(nativeDir, "README.md"), `# @lost-saint/svelint-${platform}

The ${platform} executable for [svelint](https://github.com/Lost-Saint/svelint), a fast Svelte linter.

Install [\`@lost-saint/svelint\`](https://www.npmjs.com/package/@lost-saint/svelint) instead. It brings in this package on the systems that need it.
`);
    writeFileSync(join(nativeDir, "package.json"), JSON.stringify({
      name: `@lost-saint/svelint-${platform}`, version, description, license, repository,
      os: [os], cpu: [cpu], libc: libc && [libc],
      files: [filename, "THIRD_PARTY_NOTICES"],
    }, null, 2));

    for (const file of ["svelint.cjs", "platforms.cjs"]) {
      copyFileSync(join("npm", file), join(wrapperDir, file));
    }
    chmodSync(join(wrapperDir, "svelint.cjs"), 0o755);
    copyFileSync("README.md", join(wrapperDir, "README.md"));
    copyFileSync("npm/CHANGELOG.md", join(wrapperDir, "CHANGELOG.md"));
    writeFileSync(join(wrapperDir, "package.json"), JSON.stringify({
      name, version, description, license, repository,
      bin: { svelint: "svelint.cjs" },
      engines: { node: ">=18" },
      files: ["svelint.cjs", "platforms.cjs", "CHANGELOG.md"],
      optionalDependencies: Object.fromEntries(Object.keys(platforms).map((key) => [
        `@lost-saint/svelint-${key}`, version,
      ])),
    }, null, 2));
    break;
  }
  default:
    throw new Error("Expected matrix, notes, or stage");
}
