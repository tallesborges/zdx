/**
 * The secret relay's form side (`zdx secret fill`).
 *
 * A request links here as `startapp=s_<22 base64url chars>`. The form shows
 * the request (the site comes from the helper's browser connection; labels,
 * title, and note come from the page or the agent and are untrusted), then
 * seals the values to the helper's ephemeral P-256 key, so the gateway, the
 * engine service, and the tunnel see ciphertext only.
 *
 * Scheme (the Go side is `apps/shared/secret/seal.go`; change both
 * together): z = ECDH(form key, helper key), 32 bytes; key =
 * HKDF-SHA256(z, salt = request id, info = "zdx-secret-v1"), AES-256-GCM
 * with a random 12-byte IV and additional data "<id>\n<origin>". The
 * plaintext is each value, in field order, as a 4-byte big-endian length and
 * its UTF-8 bytes.
 *
 * No `$lib` imports, so `secret-seal.test.mjs` can load it under `bun test`.
 */

const SECRET_ID = /^s_[A-Za-z0-9_-]{22}$/;
const SEAL_INFO = "zdx-secret-v1";

export interface SecretField {
  id: string;
  kind: string;
  /** The page's text for the field: untrusted. */
  label: string;
  input_type: string;
  frame_origin: string;
}

export interface SecretDescriptor {
  id: string;
  thread_id: string;
  origin: string;
  url: string;
  /** The page's title: untrusted. */
  title: string;
  fields: SecretField[];
  /** The agent's reason: unverified. */
  note?: string;
  public_key: string;
  created_at: number;
  expires_at: number;
}

export interface SealedSecret {
  public_key: string;
  iv: string;
  ciphertext: string;
}

/** The request id a `startapp` value names, or `""`. */
export function secretStartId(raw: string): string {
  const value = raw.trim();
  return SECRET_ID.test(value) ? value : "";
}

export const SECRET_KIND_NAMES: Record<string, string> = {
  password: "Password",
  otp: "One-time code",
  pin: "PIN",
  "card-number": "Card number",
  "card-cvv": "Card security code",
  "card-expiry": "Card expiry",
};

/** Kinds typed on a numeric keypad. */
export function numericKind(kind: string): boolean {
  return kind === "otp" || kind === "pin" || kind === "card-number" || kind === "card-cvv";
}

/** Seconds until the request expires (never negative). */
export function secondsLeft(expiresAt: number, nowMs: number): number {
  return Math.max(0, Math.floor(expiresAt - nowMs / 1000));
}

/** The origin's parts for display: the host is what the user must check. */
export function originParts(origin: string): { scheme: string; host: string; port: string } {
  try {
    const u = new URL(origin);
    return { scheme: u.protocol.replace(/:$/, ""), host: u.hostname, port: u.port };
  } catch {
    return { scheme: "", host: origin, port: "" };
  }
}

export function b64url(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function b64urlDecode(text: string): Uint8Array<ArrayBuffer> {
  const b64 = text.replace(/-/g, "+").replace(/_/g, "/");
  const bin = atob(b64 + "=".repeat((4 - (b64.length % 4)) % 4));
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** The plaintext frame: each value's length and bytes. Callers clear it. */
export function frameValues(values: string[]): Uint8Array<ArrayBuffer> {
  const enc = new TextEncoder();
  const parts = values.map((v) => enc.encode(v));
  const out = new Uint8Array(parts.reduce((n, p) => n + 4 + p.length, 0));
  const view = new DataView(out.buffer);
  let at = 0;
  for (const p of parts) {
    view.setUint32(at, p.length);
    out.set(p, at + 4);
    at += 4 + p.length;
    p.fill(0);
  }
  return out;
}

/** Seals the values to the request's helper key. */
export async function sealSecret(
  desc: Pick<SecretDescriptor, "id" | "origin" | "public_key">,
  values: string[],
  subtle: SubtleCrypto = globalThis.crypto.subtle,
): Promise<SealedSecret> {
  const enc = new TextEncoder();
  const helperRaw = b64urlDecode(desc.public_key);
  if (helperRaw.length !== 65 || helperRaw[0] !== 4) throw new Error("The request has no valid key.");
  const helper = await subtle.importKey("raw", helperRaw, { name: "ECDH", namedCurve: "P-256" }, false, []);
  const mine = (await subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"])) as CryptoKeyPair;
  const z = new Uint8Array(await subtle.deriveBits({ name: "ECDH", public: helper }, mine.privateKey, 256));
  const hkdf = await subtle.importKey("raw", z, "HKDF", false, ["deriveKey"]);
  z.fill(0);
  const key = await subtle.deriveKey(
    { name: "HKDF", hash: "SHA-256", salt: enc.encode(desc.id), info: enc.encode(SEAL_INFO) },
    hkdf,
    { name: "AES-GCM", length: 256 },
    false,
    ["encrypt"],
  );
  const iv = globalThis.crypto.getRandomValues(new Uint8Array(12));
  const plain = frameValues(values);
  try {
    const ciphertext = new Uint8Array(
      await subtle.encrypt({ name: "AES-GCM", iv, additionalData: enc.encode(`${desc.id}\n${desc.origin}`) }, key, plain),
    );
    const pub = new Uint8Array(await subtle.exportKey("raw", mine.publicKey));
    return { public_key: b64url(pub), iv: b64url(iv), ciphertext: b64url(ciphertext) };
  } finally {
    plain.fill(0);
  }
}
