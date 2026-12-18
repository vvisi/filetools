import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, lstatSync, mkdirSync, readFileSync, readdirSync, renameSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const scriptDirectory = dirname(fileURLToPath(import.meta.url));
const repositoryRoot = resolve(scriptDirectory, "..");
const packageConfig = JSON.parse(readFileSync(join(repositoryRoot, "package.json"), "utf8"));
const tauriConfig = JSON.parse(readFileSync(join(repositoryRoot, "src-tauri/tauri.conf.json"), "utf8"));
const operatingSystem = process.platform;
const [target, ...extra] = process.argv.slice(2);
if (extra.length || (target && target !== "--macos")) {
  throw new Error("Usage: pnpm package:release [--macos]");
}
if (target && !["linux", "darwin"].includes(operatingSystem)) {
  throw new Error("Build macOS packages on macOS or Linux with the macOS cross toolchain");
}

function run(command, argumentsList, options = {}) {
  const result = spawnSync(command, argumentsList, {
    cwd: repositoryRoot,
    stdio: "inherit",
    ...options,
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(command + " exited with status " + result.status);
  }
}

function runPnpm(argumentsList) {
  if (process.env.npm_execpath) {
    run(process.execPath, [process.env.npm_execpath, ...argumentsList]);
    return;
  }
  if (operatingSystem === "win32") {
    throw new Error("Run Windows package builds through pnpm package:release so the package manager can be resolved safely");
  }
  run("pnpm", argumentsList);
}

function getCargoTargetDirectory() {
  const output = execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
    cwd: repositoryRoot,
    encoding: "utf8",
  });
  return JSON.parse(output).target_directory;
}

function sha256(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function preserveExistingOutput(path) {
  const existing = lstatSync(path, { throwIfNoEntry: false });
  if (!existing) return;
  if (!existing.isDirectory()) throw new Error("Unexpected output path: " + path);
  const timestamp = new Date().toISOString().replaceAll(":", "-");
  renameSync(path, path + ".previous-" + timestamp);
}

function git(...args) {
  return execFileSync("git", args, { cwd: repositoryRoot, encoding: "utf8" }).trim();
}

function publishHostBundles(platform, suffixes, targetDirectory, buildDetails = {}) {
  const version = packageConfig.version;
  const releaseDirectory = join(repositoryRoot, "artifacts/release", "FileTools-" + version + "-" + platform);
  const revision = git("rev-parse", "HEAD");
  const dirty = Boolean(git("status", "--porcelain"));
  const bundles = Object.entries(suffixes).map(([type, suffix]) => {
    const directory = join(targetDirectory, "release/bundle", type);
    const expectedName = tauriConfig.productName + "_" + version + "_" + suffix;
    const entries = readdirSync(directory, { withFileTypes: true }).filter(
      entry => entry.isFile() && entry.name.toLowerCase() === expectedName.toLowerCase(),
    );
    if (entries.length !== 1) {
      throw new Error("Expected a single " + expectedName + " in " + directory);
    }
    return { name: entries[0].name, source: join(directory, entries[0].name) };
  });
  preserveExistingOutput(releaseDirectory);
  mkdirSync(releaseDirectory, { recursive: true });
  const files = bundles.map(({ name, source }) => {
    const destination = join(releaseDirectory, name);
    copyFileSync(source, destination);
    return { name, size: statSync(destination).size, sha256: sha256(destination) };
  });

  const manifestName = "release-manifest-" + platform + ".json";
  const source = {
    revision,
    branch: git("rev-parse", "--abbrev-ref", "HEAD"),
    dirty,
  };
  writeFileSync(
    join(releaseDirectory, manifestName),
    JSON.stringify({
      schemaVersion: 3,
      productName: tauriConfig.productName,
      productVersion: packageConfig.version,
      platform,
      ...buildDetails,
      verifiedAtUtc: new Date().toISOString(),
      builtAtUtc: new Date().toISOString(),
      source,
      toolchain: {
        node: process.version,
        pnpm: execFileSync("pnpm", ["--version"], { cwd: repositoryRoot, encoding: "utf8" }).trim(),
        cargo: execFileSync("cargo", ["--version"], { cwd: repositoryRoot, encoding: "utf8" }).trim(),
        rustc: execFileSync("rustc", ["--version"], { cwd: repositoryRoot, encoding: "utf8" }).trim(),
      },
      lockFiles: {
        cargoLockSha256: sha256(join(repositoryRoot, "Cargo.lock")),
        pnpmLockSha256: sha256(join(repositoryRoot, "pnpm-lock.yaml")),
      },
      awsCliAcceptance: {
        status: "unverified",
        reasons: ["live-obs-acceptance-evidence-not-supplied"],
      },
      awsCliRuntime: {
        distribution: "external-system-installation",
        minimumVersion: "2.36.34",
        status: "unverified",
      },
      artifacts: files,
    }, null, 2) + "\n",
  );
  const manifestHash = sha256(join(releaseDirectory, manifestName));
  const checksums = [...files, { name: manifestName, sha256: manifestHash }]
    .map(file => file.sha256 + "  " + file.name).join("\n") + "\n";
  writeFileSync(join(releaseDirectory, "SHA256SUMS-" + platform + ".txt"), checksums);
  console.log("Created " + files.length + " release bundle(s) in " + releaseDirectory);
}

run(process.execPath, ["scripts/check-release-version.mjs"]);

if (operatingSystem === "win32") {
  run("powershell.exe", [
    "-NoLogo",
    "-NoProfile",
    "-ExecutionPolicy",
    "Bypass",
    "-File",
    join(repositoryRoot, "scripts/package-release.ps1"),
    "-Target",
    "All",
  ]);
} else {
  if (operatingSystem === "darwin") {
    run("bash", ["scripts/generate-macos-icon.sh"]);
  }
  runPnpm(["verify"]);
  const targetDirectory = getCargoTargetDirectory();
  if (operatingSystem === "linux" && target === "--macos") {
    const universal = join(targetDirectory, "universal-apple-darwin");
    run("python3", ["scripts/package-macos-cross.py", targetDirectory]);
    publishHostBundles("macos-universal", { dmg: "universal.dmg" }, universal, {
      buildHost: "linux",
      architectures: ["x86_64", "arm64"],
      signing: "ad-hoc",
      notarized: false,
      macosLaunchTest: "unverified",
    });
  } else if (operatingSystem === "linux") {
    if (process.arch !== "x64") {
      throw new Error("Linux release packaging currently targets x86_64 only");
    }
    runPnpm(["exec", "tauri", "build", "--ci", "--config", "src-tauri/tauri.linux.conf.json", "--bundles", "appimage,deb"]);
    publishHostBundles("linux-x86_64", { appimage: "amd64.AppImage", deb: "amd64.deb" }, targetDirectory);
  } else if (operatingSystem === "darwin") {
    runPnpm(["exec", "tauri", "build", "--ci", "--config", "src-tauri/tauri.macos.conf.json", "--target", "universal-apple-darwin", "--bundles", "dmg"]);
    publishHostBundles("macos-universal", { dmg: "universal.dmg" }, join(targetDirectory, "universal-apple-darwin"));
  } else {
    throw new Error("Release packaging is supported on Windows, Linux x86_64, and macOS");
  }
}
