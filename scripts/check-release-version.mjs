import { readFileSync } from "node:fs";

const packageConfig = JSON.parse(readFileSync(new URL("../package.json", import.meta.url)));
const tauriConfig = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url)));
const manifests = [
  "../crates/filetools-core/Cargo.toml",
  "../crates/filetools-tauri/Cargo.toml",
  "../src-tauri/Cargo.toml",
];

const expectedVersion = packageConfig.version;
if (!/^\d+\.\d+\.\d+$/.test(expectedVersion)) {
  throw new Error("Expected a three-part release version in package.json");
}
const lockPackages = readFileSync(new URL("../Cargo.lock", import.meta.url), "utf8").split("[[package]]");
const manifestVersions = manifests.map((manifest) => {
  const contents = readFileSync(new URL(manifest, import.meta.url), "utf8");
  const packageStart = contents.indexOf("[package]");
  const nextSection = contents.indexOf("\n[", packageStart + "[package]".length);
  const packageSection = contents.slice(packageStart, nextSection === -1 ? undefined : nextSection);
  const name = packageSection.match(/^name\s*=\s*"([^"]+)"/m)?.[1];
  const locked = lockPackages.find(entry => entry.trimStart().startsWith('name = "' + name + '"'));
  if (locked?.match(/^version\s*=\s*"([^"]+)"/m)?.[1] !== expectedVersion) {
    throw new Error("Cargo.lock does not match the release version for " + name);
  }
  const version = packageSection.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
  if (!version) {
    throw new Error("Package version is missing from " + manifest);
  }
  return [manifest, version];
});

const actualVersions = [["package.json", expectedVersion], ["tauri.conf.json", tauriConfig.version], ...manifestVersions];
for (const [source, version] of actualVersions) {
  if (version !== expectedVersion) {
    throw new Error(source + " has version " + version + ", expected " + expectedVersion);
  }
}

const releaseTag = process.argv[2];
if (releaseTag && releaseTag !== "v" + expectedVersion) {
  throw new Error("Release tag " + releaseTag + " does not match version " + expectedVersion);
}

console.log("Release version " + expectedVersion + " is consistent across application manifests");
