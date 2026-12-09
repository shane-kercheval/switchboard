// Verifies a minisign signature with Node's built-in crypto, so that the release
// job needs no program from outside the lockfile and the pinned toolchains.
// Takes the decoded public key, the signed file, and the decoded signature, as
// Tauri writes them: UTF-8 text whose lines end in a line feed, with canonical
// base64. Prints the trusted comment's text, and exits 1 on any other input.
//
// Usage: node scripts/minisign-verify.mjs <public key> <file> <signature>
import { isUtf8 } from "node:buffer";
import { createHash, createPublicKey, verify } from "node:crypto";
import { readFileSync } from "node:fs";

function fail(message) {
  process.stderr.write(`FAIL ${message}\n`);
  process.exit(1);
}

// Node's decoder skips characters outside the alphabet and accepts missing
// padding, and the updater's decoder does not, so the text must re-encode to
// itself.
function canonicalBase64(text, what) {
  const bytes = Buffer.from(text, "base64");
  if (text.length === 0 || bytes.toString("base64") !== text) {
    fail(`${what} is not canonical base64`);
  }
  return bytes;
}

function lines(text, count, what) {
  if (text.includes("\r")) fail(`${what} holds a carriage return`);
  if (!text.endsWith("\n")) fail(`${what} does not end in a line feed`);
  const parts = text.slice(0, -1).split("\n");
  if (parts.length !== count) fail(`${what} has ${parts.length} lines, not ${count}`);
  return parts;
}

// The updater decodes the key and the signature as UTF-8 and rejects any other
// bytes. The text is then read as latin1, which keeps every byte as one character.
function readText(path, what) {
  const bytes = readFileSync(path);
  if (!isUtf8(bytes)) fail(`${what} is not UTF-8 text, which the updater requires`);
  return bytes.toString("latin1");
}

// minisign shows a key id as the hexadecimal of its 8 bytes read little-endian.
function keyIdText(id) {
  return Buffer.from(id).reverse().toString("hex").toUpperCase();
}

if (process.argv.length !== 5) {
  process.stderr.write("usage: node scripts/minisign-verify.mjs <public key> <file> <signature>\n");
  process.exit(2);
}
const [keyPath, filePath, signaturePath] = process.argv.slice(2);

const keyLines = lines(readText(keyPath, "the public key"), 2, "the public key");
if (!keyLines[0].startsWith("untrusted comment:")) fail("the public key does not start with an untrusted comment");
const keyBytes = canonicalBase64(keyLines[1], "the public key's key line");
if (keyBytes.length !== 42 || keyBytes.subarray(0, 2).toString("latin1") !== "Ed") {
  fail("the public key's key line is not an Ed25519 key");
}
const keyId = keyBytes.subarray(2, 10);
const publicKey = createPublicKey({
  key: { kty: "OKP", crv: "Ed25519", x: keyBytes.subarray(10).toString("base64url") },
  format: "jwk",
});

const signatureLines = lines(readText(signaturePath, "the signature"), 4, "the signature");
if (!signatureLines[0].startsWith("untrusted comment:")) fail("the signature does not start with an untrusted comment");
const signatureBytes = canonicalBase64(signatureLines[1], "the signature line");
if (signatureBytes.length !== 74) fail("the signature line does not hold an algorithm, a key id, and a signature");
const algorithm = signatureBytes.subarray(0, 2).toString("latin1");
const signatureKeyId = signatureBytes.subarray(2, 10);
const signature = signatureBytes.subarray(10);
const trustedPrefix = "trusted comment: ";
if (!signatureLines[2].startsWith(trustedPrefix)) fail("the third line of the signature is not a trusted comment");
const trustedComment = Buffer.from(signatureLines[2].slice(trustedPrefix.length), "latin1");
const globalSignature = canonicalBase64(signatureLines[3], "the global signature line");
if (globalSignature.length !== 64) fail("the global signature is not 64 bytes");

if (!signatureKeyId.equals(keyId)) {
  fail(`the signature's key id is ${keyIdText(signatureKeyId)}, and the public key's is ${keyIdText(keyId)}`);
}

const file = readFileSync(filePath);
let signed;
if (algorithm === "ED") {
  signed = createHash("blake2b512").update(file).digest();
} else if (algorithm === "Ed") {
  signed = file;
} else {
  fail(`the signature's algorithm '${algorithm}' is neither ED nor Ed`);
}
if (!verify(null, signed, publicKey, signature)) fail("the signature does not verify against the public key");
if (!verify(null, Buffer.concat([signature, trustedComment]), publicKey, globalSignature)) {
  fail("the global signature does not verify, so the trusted comment was changed");
}
process.stdout.write(Buffer.concat([trustedComment, Buffer.from("\n")]));
