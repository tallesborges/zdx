import { expect, test } from "bun:test";
import { clock, endedLine, expiryLine, historyLine, isShareStatus, pastExpiryHere, remaining, SHARE_EXPIRIES } from "./src/lib/share.ts";

const NOW = new Date(2026, 11, 16, 14, 30).getTime();
const at = (y, m, d, h = 12, min = 0) => new Date(y, m - 1, d, h, min).toISOString();
const link = (expires_at) => ({
  url: `https://share.zdx.dev/s/${"A".repeat(43)}`,
  created_at: at(2026, 12, 16, 9, 0),
  expires_at,
  sha256: "a".repeat(64),
  size_bytes: 1200,
  updated_at: null,
});

test("the expiry choices are the Worker's, 7 days in the middle", () => {
  expect(SHARE_EXPIRIES.map((e) => e.value)).toEqual(["24h", "7d", "30d", "never"]);
});

test("remaining counts down in days, hours, minutes", () => {
  expect(remaining(new Date(NOW + 6 * 86_400_000 + 23 * 3_600_000 + 59_000).toISOString(), NOW)).toBe("in 6d 23h");
  expect(remaining(new Date(NOW + 7 * 86_400_000).toISOString(), NOW)).toBe("in 7d");
  expect(remaining(new Date(NOW + 5 * 3_600_000 + 12 * 60_000).toISOString(), NOW)).toBe("in 5h 12m");
  expect(remaining(new Date(NOW + 2 * 3_600_000).toISOString(), NOW)).toBe("in 2h");
  expect(remaining(new Date(NOW + 3 * 60_000 + 5_000).toISOString(), NOW)).toBe("in 3m");
  expect(remaining(new Date(NOW + 20_000).toISOString(), NOW)).toBe("in under a minute");
});

test("clock names nearby days and keeps the year when it differs", () => {
  // Times follow the locale (24 h or AM/PM); the day words do not.
  expect(clock(at(2026, 12, 16, 18, 5), NOW)).toMatch(/^today \d/);
  expect(clock(at(2026, 12, 15, 9, 0), NOW)).toMatch(/^yesterday \d/);
  expect(clock(at(2026, 12, 17, 9, 0), NOW)).toMatch(/^tomorrow \d/);
  expect(clock(at(2026, 12, 23, 14, 30), NOW)).toContain("23");
  expect(clock(at(2027, 1, 15, 14, 30), NOW)).toContain("2027");
});

test("a link past its expiry on this device stays a link until the Worker says so", () => {
  const passed = link(new Date(NOW - 1000).toISOString());
  expect(pastExpiryHere(passed, NOW)).toBe(true);
  expect(expiryLine(passed, NOW)).toMatch(/^Expiry time reached \(today \d.*\)\. Checking the link…$/);
  expect(pastExpiryHere(link(new Date(NOW + 1000).toISOString()), NOW)).toBe(false);
  expect(pastExpiryHere(link(null), NOW)).toBe(false);
});

test("lines for an active and an ended link", () => {
  expect(expiryLine(link(null), NOW)).toBe("Never expires. It works until you revoke it.");
  expect(expiryLine(link(new Date(NOW + 2 * 3_600_000).toISOString()), NOW)).toMatch(/^Expires in 2h · today \d/);
  expect(endedLine({ reason: "revoked", at: at(2026, 12, 16, 10, 0) }, NOW)).toMatch(/^Your last link was revoked today \d.*\. A new link gets a new address\.$/);
  expect(endedLine({ reason: "expired", at: at(2026, 12, 15, 10, 0) }, NOW)).toMatch(/^Your last link expired yesterday \d/);
  expect(endedLine({ reason: "revoked", at: at(2026, 12, 16, 10, 0) }, NOW, false)).toMatch(/^Your last link was revoked today \d[^.]*\.$/);
});

test("the history line adds when the shared version was last updated", () => {
  expect(historyLine(link(null), NOW)).toMatch(/^Created today \d[^·]*$/);
  expect(historyLine({ ...link(null), updated_at: at(2026, 12, 16, 13, 5) }, NOW)).toMatch(/^Created today \d.* · updated today \d/);
});

test("only the gateway's shape counts as a status", () => {
  expect(isShareStatus({ share: null, ended: null })).toBe(true);
  expect(isShareStatus({ share: link(null), ended: null })).toBe(true);
  expect(isShareStatus({ share: { ...link(null), updated_at: at(2026, 12, 16, 13, 5) }, ended: null })).toBe(true);
  expect(isShareStatus({ share: { ...link(null), updated_at: undefined }, ended: null })).toBe(true);
  expect(isShareStatus({ share: { ...link(null), updated_at: "yesterday" }, ended: null })).toBe(false);
  expect(isShareStatus({ share: { ...link(null), updated_at: 5 }, ended: null })).toBe(false);
  expect(isShareStatus({ share: null, ended: { reason: "revoked", at: at(2026, 12, 1) } })).toBe(true);
  expect(isShareStatus({ share: link(null), ended: { reason: "revoked", at: at(2026, 12, 1) } })).toBe(false);
  expect(isShareStatus({ share: { ...link(null), url: "javascript:alert(1)" }, ended: null })).toBe(false);
  expect(isShareStatus({ share: { ...link(null), url: "https://share.zdx.dev/s/short" }, ended: null })).toBe(false);
  expect(isShareStatus({ share: null, ended: { reason: "deleted", at: at(2026, 12, 1) } })).toBe(false);
  expect(isShareStatus({ share: undefined, ended: null })).toBe(false);
  expect(isShareStatus(null)).toBe(false);
});
