import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import platforms from "../npm/platforms.cjs";

const [artifactDir] = process.argv.slice(2);
const { version } = JSON.parse(readFileSync("npm/package.json", "utf8"));
const registry = "https://registry.npmjs.org";
const packages = Object.keys(platforms).map((platform) => ({
  name: `@lost-saint/svelint-${platform}`,
  path: join(artifactDir, platform, `lost-saint-svelint-${platform}-${version}.tgz`),
}));
packages.push({
  name: "@lost-saint/svelint",
  path: join(artifactDir, "linux-x64", `lost-saint-svelint-${version}.tgz`),
});

const artifacts = packages.map(({ name, path }) => ({
  name, path, integrity: `sha512-${createHash("sha512").update(readFileSync(path)).digest("base64")}`,
}));

async function registryIntegrity(name) {
  const response = await fetch(`${registry}/${encodeURIComponent(name)}/${version}`, {
    cache: "no-store",
    signal: AbortSignal.timeout(15_000),
  });
  if (response.status === 404) return null;
  if (!response.ok) throw new Error(`Registry lookup for ${name}@${version} returned ${response.status}`);
  const { dist } = await response.json();
  if (!dist?.integrity) throw new Error(`Missing registry integrity for ${name}@${version}`);
  return dist.integrity;
}

function checkIntegrity(artifact, integrity) {
  if (integrity !== artifact.integrity) {
    throw new Error(`${artifact.name}@${version} already exists with a different tarball`);
  }
}

const existing = await Promise.all(artifacts.map(({ name }) => registryIntegrity(name)));
for (const [index, artifact] of artifacts.entries()) {
  if (existing[index]) checkIntegrity(artifact, existing[index]);
}

function publish(index) {
  const { name, path } = artifacts[index];
  if (existing[index]) {
    console.log(`${name}@${version} is already published with this tarball`);
    return;
  }
  execFileSync("npm", ["publish", path, "--access", "public", "--registry", registry], { stdio: "inherit" });
}

// npm can take minutes to process a package.
async function waitUntilAvailable(artifact) {
  const deadline = Date.now() + 15 * 60_000;
  for (;;) {
    const integrity = await registryIntegrity(artifact.name);
    if (integrity) {
      checkIntegrity(artifact, integrity);
      return;
    }
    if (Date.now() > deadline) throw new Error(`${artifact.name}@${version} is still unavailable in the registry`);
    await new Promise((resolve) => setTimeout(resolve, 5_000));
  }
}

// The wrapper comes last, when the packages it depends on can be installed.
const wrapper = artifacts.length - 1;
for (let index = 0; index < wrapper; index += 1) publish(index);
await Promise.all(artifacts.slice(0, wrapper).map(waitUntilAvailable));
publish(wrapper);
await waitUntilAvailable(artifacts[wrapper]);
