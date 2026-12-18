import fs from "node:fs";
import path from "node:path";
import process from "node:process";

const budgets = {
  mainJavaScript: 710_000,
  totalJavaScript: 750_000,
  totalCss: 80_000,
};

const distRoot = path.resolve(process.cwd(), process.argv[2] ?? "dist");
const distPrefix = `${distRoot}${path.sep}`;

function collectFiles(directory) {
  const files = [];
  for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
    const entryPath = path.join(directory, entry.name);
    if (entry.isSymbolicLink()) {
      throw new Error(`Bundle output must not contain symbolic links: ${entryPath}`);
    }
    if (entry.isDirectory()) {
      files.push(...collectFiles(entryPath));
    } else if (entry.isFile()) {
      files.push(entryPath);
    }
  }
  return files;
}

function formatBytes(bytes) {
  return `${(bytes / 1_000).toFixed(2)} kB`;
}

function resolveEntryScript(indexHtml) {
  for (const match of indexHtml.matchAll(/<script\b[^>]*>/giu)) {
    const tag = match[0];
    const type = /\btype=["']([^"']+)["']/iu.exec(tag)?.[1];
    const source = /\bsrc=["']([^"']+)["']/iu.exec(tag)?.[1];
    if (type !== "module" || !source) {
      continue;
    }

    const cleanSource = decodeURIComponent(source.split(/[?#]/u, 1)[0]);
    if (/^[a-z][a-z\d+.-]*:/iu.test(cleanSource)) {
      throw new Error(`Main module script must be emitted inside dist: ${source}`);
    }
    const relativeSource = cleanSource.replace(/^[/\\]+/u, "");
    const entryPath = path.resolve(distRoot, relativeSource);
    if (entryPath !== distRoot && !entryPath.startsWith(distPrefix)) {
      throw new Error(`Main module script escapes dist: ${source}`);
    }
    return entryPath;
  }
  throw new Error("dist/index.html does not reference a module entry script");
}

if (!fs.existsSync(distRoot) || !fs.statSync(distRoot).isDirectory()) {
  throw new Error(`Bundle output directory is missing: ${distRoot}`);
}

const files = collectFiles(distRoot);
const sourceMaps = files.filter((filePath) => filePath.toLowerCase().endsWith(".map"));
const javaScriptFiles = files.filter((filePath) => filePath.toLowerCase().endsWith(".js"));
const cssFiles = files.filter((filePath) => filePath.toLowerCase().endsWith(".css"));
const indexPath = path.join(distRoot, "index.html");

if (!fs.existsSync(indexPath)) {
  throw new Error(`Bundle entry HTML is missing: ${indexPath}`);
}

const mainJavaScriptPath = resolveEntryScript(fs.readFileSync(indexPath, "utf8"));
if (!fs.existsSync(mainJavaScriptPath) || !fs.statSync(mainJavaScriptPath).isFile()) {
  throw new Error(`Main JavaScript bundle is missing: ${mainJavaScriptPath}`);
}

const mainJavaScript = fs.statSync(mainJavaScriptPath).size;
const totalJavaScript = javaScriptFiles.reduce(
  (total, filePath) => total + fs.statSync(filePath).size,
  0,
);
const totalCss = cssFiles.reduce((total, filePath) => total + fs.statSync(filePath).size, 0);
const failures = [];

if (sourceMaps.length > 0) {
  failures.push(
    `production bundle contains source maps: ${sourceMaps
      .map((filePath) => path.relative(distRoot, filePath))
      .join(", ")}`,
  );
}
if (mainJavaScript > budgets.mainJavaScript) {
  failures.push(
    `main JavaScript ${formatBytes(mainJavaScript)} exceeds ${formatBytes(budgets.mainJavaScript)}`,
  );
}
if (totalJavaScript > budgets.totalJavaScript) {
  failures.push(
    `total JavaScript ${formatBytes(totalJavaScript)} exceeds ${formatBytes(budgets.totalJavaScript)}`,
  );
}
if (totalCss > budgets.totalCss) {
  failures.push(`total CSS ${formatBytes(totalCss)} exceeds ${formatBytes(budgets.totalCss)}`);
}

console.log(`Bundle directory: ${distRoot}`);
console.log(
  `Main JavaScript: ${formatBytes(mainJavaScript)} / ${formatBytes(budgets.mainJavaScript)} (${path.relative(
    distRoot,
    mainJavaScriptPath,
  )})`,
);
console.log(`Total JavaScript: ${formatBytes(totalJavaScript)} / ${formatBytes(budgets.totalJavaScript)}`);
console.log(`Total CSS: ${formatBytes(totalCss)} / ${formatBytes(budgets.totalCss)}`);
console.log(`Source maps: ${sourceMaps.length}`);

if (failures.length > 0) {
  for (const failure of failures) {
    console.error(`Bundle budget failure: ${failure}`);
  }
  process.exitCode = 1;
}
