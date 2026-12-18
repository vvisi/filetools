// Check native output before it is accepted as a Windows release.
import { readFileSync } from "node:fs";

const contents = readFileSync(process.argv[2]);
const paths = [process.env.USERPROFILE, process.cwd()]
  .filter(Boolean).flatMap(path => [path, path.replaceAll("\\", "/")]);
const site = process.env.FILETOOLS_GITLAB_PROJECT_API;
if (site) paths.push(new URL(site).host);
for (const encoding of ["latin1", "utf16le"]) {
  const text = contents.toString(encoding);
  if (/[a-z]:[\\/]+(?:users|repos)[\\/]+/iu.test(text) ||
      /-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----|(?:gh[pousr]_|glpat-)[\w-]{20,}/u.test(text) ||
      paths.some(path => text.includes(path))) {
    throw new Error("Release contains local paths, site details or credentials. Check native build inputs and use a neutral Cargo cache directory.");
  }
}
console.log("Windows release privacy check passed");
