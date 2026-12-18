import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const frontendRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

function read(relativePath: string): string {
  return fs.readFileSync(path.resolve(frontendRoot, relativePath), "utf8");
}

function sourceFiles(directory: string): string[] {
  return fs.readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const filePath = path.join(directory, entry.name);
    if (entry.isDirectory()) return sourceFiles(filePath);
    return /\.(test|spec)\.[cm]?[jt]sx?$/.test(entry.name) || entry.name === "setup.ts" ? [] : [filePath];
  });
}

describe("frontend design contracts", () => {
  it("keeps the accepted density, focus, theme and reduced-motion tokens", () => {
    const styles = read("src/styles.css");
    const buttons = read("src/components/ui/button.tsx");
    const table = read("src/components/shared/virtual-data-table.tsx");
    const shell = read("src/app/app-shell.tsx");
    expect(shell).toContain("p-6");
    expect(buttons).toContain("h-9");
    expect(buttons).toContain("h-10");
    expect(table).toContain("h-11");
    expect(styles).toContain(":root.dark");
    expect(styles).toContain(":focus-visible");
    expect(styles).toContain("prefers-reduced-motion");
  });

  it("uses no remote runtime assets, legacy clients, or four-column forms", () => {
    const files = sourceFiles(path.resolve(frontendRoot, "src"));
    const runtime = [read("index.html"), ...files.map((file) => fs.readFileSync(file, "utf8"))].join("\n");
    expect(runtime).not.toMatch(/<(?:script|link|img)[^>]+(?:src|href)=["']https?:\/\//i);
    expect(runtime).not.toMatch(/@import\s+url|fonts\.google|EventSource|\bfetch\s*\(|gpui|gpui-component|axum|ureq/i);
    expect(runtime).not.toMatch(/grid-cols-[4-9]/);
  });
});
