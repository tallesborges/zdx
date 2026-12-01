import { expect, test } from "bun:test";
import {
  b64url,
  b64urlDecode,
  frameValues,
  numericKind,
  originParts,
  sealSecret,
  secondsLeft,
  secretStartId,
} from "./src/lib/secretSeal.ts";

const ID = "s_AAAAAAAAAAAAAAAAAAAAAA";
const ORIGIN = "https://login.example.com";

// The helper's side (apps/shared/secret/seal.go), in WebCrypto.
async function open(helper, id, origin, sealed) {
  const subtle = crypto.subtle;
  const peer = await subtle.importKey("raw", b64urlDecode(sealed.public_key), { name: "ECDH", namedCurve: "P-256" }, false, []);
  const z = await subtle.deriveBits({ name: "ECDH", public: peer }, helper.privateKey, 256);
  const hkdf = await subtle.importKey("raw", z, "HKDF", false, ["deriveKey"]);
  const enc = new TextEncoder();
  const key = await subtle.deriveKey(
    { name: "HKDF", hash: "SHA-256", salt: enc.encode(id), info: enc.encode("zdx-secret-v1") },
    hkdf,
    { name: "AES-GCM", length: 256 },
    false,
    ["decrypt"],
  );
  const plain = new Uint8Array(
    await subtle.decrypt(
      { name: "AES-GCM", iv: b64urlDecode(sealed.iv), additionalData: enc.encode(`${id}\n${origin}`) },
      key,
      b64urlDecode(sealed.ciphertext),
    ),
  );
  const values = [];
  const view = new DataView(plain.buffer);
  for (let at = 0; at < plain.length; ) {
    const n = view.getUint32(at);
    values.push(new TextDecoder().decode(plain.slice(at + 4, at + 4 + n)));
    at += 4 + n;
  }
  return values;
}

test("sealed values open only for their request and origin", async () => {
  const helper = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
  const pub = b64url(new Uint8Array(await crypto.subtle.exportKey("raw", helper.publicKey)));
  const sealed = await sealSecret({ id: ID, origin: ORIGIN, public_key: pub }, ["pässwörd 🔑", "", "042"]);
  expect(sealed.public_key).not.toBe(pub);
  expect(b64urlDecode(sealed.iv).length).toBe(12);
  expect(await open(helper, ID, ORIGIN, sealed)).toEqual(["pässwörd 🔑", "", "042"]);
  await expect(open(helper, ID, "https://other.example", sealed)).rejects.toThrow();
  await expect(open(helper, "s_BBBBBBBBBBBBBBBBBBBBBB", ORIGIN, sealed)).rejects.toThrow();
});

test("a request without a valid key is refused", async () => {
  await expect(sealSecret({ id: ID, origin: ORIGIN, public_key: "AAAA" }, ["x"])).rejects.toThrow();
});

test("secret start parameters", () => {
  expect(secretStartId(` ${ID} `)).toBe(ID);
  expect(secretStartId("s_short")).toBe("");
  expect(secretStartId("telegram--100-topic-1")).toBe("");
  expect(secretStartId(`a_0123456789abcdef_${ID}`)).toBe("");
  // Within Telegram's start-parameter rules.
  expect(ID).toMatch(/^[\w-]{1,64}$/);
});

test("framing, display helpers", () => {
  expect(Array.from(frameValues(["ab", ""]))).toEqual([0, 0, 0, 2, 97, 98, 0, 0, 0, 0]);
  expect(originParts("https://xn--80ak6aa92e.com:8443")).toEqual({ scheme: "https", host: "xn--80ak6aa92e.com", port: "8443" });
  expect(originParts("http://127.0.0.1:3000").host).toBe("127.0.0.1");
  expect(secondsLeft(100, 40_500)).toBe(59);
  expect(secondsLeft(100, 200_000)).toBe(0);
  expect(numericKind("card-cvv")).toBe(true);
  expect(numericKind("password")).toBe(false);
  expect(b64urlDecode(b64url(new Uint8Array([0, 255, 250, 1])))).toEqual(new Uint8Array([0, 255, 250, 1]));
});
