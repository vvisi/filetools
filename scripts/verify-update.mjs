// Public-key-only release check. No access to the signing profile is required.
import { strict as assert } from "node:assert";
import { createHash, createPublicKey, verify } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const directory = process.argv[2];
assert(directory, "Pass a FileTools Windows release directory");
const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url)));
const { version } = config;
const name = `FileTools_${version}_x64-setup.exe`;
const feed = JSON.parse(readFileSync(join(directory, "latest.json")));
const update = feed.platforms["windows-x86_64"];
assert.equal(feed.version, version);
assert.equal(update.url, `https://github.com/vvisi/filetools/releases/download/v${version}/${name}`);
assert.equal(update.signature, readFileSync(join(directory, name + ".sig"), "utf8").trim());

// The Minisign ED format signs a BLAKE2b-512 digest and authenticates the
// raw Ed25519 signature plus the trusted comment with a second signature.
const lines = (value) => Buffer.from(value, "base64").toString("utf8").trimEnd().split(/\r?\n/);
const key = Buffer.from(lines(config.plugins.updater.pubkey)[1], "base64");
const [, payload, comment, global] = lines(update.signature);
const signature = Buffer.from(payload, "base64");
assert.equal(key.length, 42);
assert.equal(signature.length, 74);
assert.equal(signature.toString("ascii", 0, 2), "ED");
assert(key.subarray(2, 10).equals(signature.subarray(2, 10)), "Unexpected signing key");
const publicKey = createPublicKey({
  format: "jwk",
  key: { kty: "OKP", crv: "Ed25519", x: key.subarray(10).toString("base64url") },
});
const digest = createHash("blake2b512").update(readFileSync(join(directory, name))).digest();
const raw = signature.subarray(10);
assert(verify(null, digest, publicKey, raw), "Installer verification failed");
assert.equal(comment, `trusted comment: file:${name}\tversion:${version}`);
const signed = Buffer.concat([raw, Buffer.from(comment.slice("trusted comment: ".length))]);
assert(verify(null, signed, publicKey, Buffer.from(global, "base64")), "Version verification failed");
console.log(`Verified FileTools ${version} Windows installer and signed version`);
