/**
 * Public links for HTML artifacts: the link state the gateway answers
 * (`/api/threads/{id}/artifacts/share`, from the share Worker), the expiry
 * choices, and how the Share sheet words times. The Worker owns every rule
 * (expiry, revocation, one link per file, which version a link shows); this
 * file only reads its answers. No `$lib` imports; tested by `share.test.mjs`.
 */

export type ShareExpiry = "24h" | "7d" | "30d" | "never";

/** The Worker's choices, counted from the moment a link is created or changed. */
export const SHARE_EXPIRIES: readonly { value: ShareExpiry; label: string }[] = [
  { value: "24h", label: "24 hours" },
  { value: "7d", label: "7 days" },
  { value: "30d", label: "30 days" },
  { value: "never", label: "Never" },
];

export const DEFAULT_EXPIRY: ShareExpiry = "7d";

export interface ShareLink {
  url: string;
  created_at: string;
  /** `null`: the link works until it is revoked. */
  expires_at: string | null;
  /** SHA-256 of the snapshot: the version of the file the link shows. */
  sha256: string;
  size_bytes: number;
  /** When Update shared version last replaced the snapshot; `null` (or
   *  missing) when never. */
  updated_at?: string | null;
}

export interface ShareEnded {
  reason: "expired" | "revoked";
  at: string;
}

/** `share` while a link is active; else `ended` when the last one stopped
 *  working (both `null` when the file was never shared). */
export interface ShareStatus {
  share: ShareLink | null;
  ended: ShareEnded | null;
}

const HEX64 = /^[0-9a-f]{64}$/;

/** Accepts only the shape the gateway sends; anything else is a broken answer. */
export function isShareStatus(value: unknown): value is ShareStatus {
  if (!value || typeof value !== "object") return false;
  const { share, ended } = value as Record<string, unknown>;
  if (share !== null) {
    if (!share || typeof share !== "object") return false;
    const link = share as Record<string, unknown>;
    if (
      typeof link.url !== "string" ||
      !/^https?:\/\/[^/]+\/s\/[A-Za-z0-9_-]{43}$/.test(link.url) ||
      typeof link.created_at !== "string" ||
      Number.isNaN(Date.parse(link.created_at)) ||
      (link.expires_at !== null && (typeof link.expires_at !== "string" || Number.isNaN(Date.parse(link.expires_at)))) ||
      typeof link.sha256 !== "string" ||
      !HEX64.test(link.sha256) ||
      typeof link.size_bytes !== "number" ||
      (link.updated_at != null && (typeof link.updated_at !== "string" || Number.isNaN(Date.parse(link.updated_at))))
    ) {
      return false;
    }
  }
  if (ended !== null) {
    if (!ended || typeof ended !== "object") return false;
    const end = ended as Record<string, unknown>;
    if ((end.reason !== "expired" && end.reason !== "revoked") || typeof end.at !== "string" || Number.isNaN(Date.parse(end.at))) {
      return false;
    }
  }
  return share === null || ended === null;
}

/** The device clock says the link's expiry passed. Only a hint: the Worker
 *  decides, so the sheet reads the state again and keeps the link (and
 *  Revoke) on screen until the Worker says it ended. A fast clock must never
 *  make an active link look private. */
export function pastExpiryHere(link: ShareLink, now: number): boolean {
  return link.expires_at !== null && Date.parse(link.expires_at) <= now;
}

/** `in 6d 23h` / `in 5h 12m` / `in 3m` / `in under a minute`. */
export function remaining(at: string, now: number): string {
  const secs = Math.floor((Date.parse(at) - now) / 1000);
  if (secs < 60) return "in under a minute";
  const days = Math.floor(secs / 86_400);
  const hours = Math.floor((secs % 86_400) / 3_600);
  const mins = Math.floor((secs % 3_600) / 60);
  if (days > 0) return hours > 0 ? `in ${days}d ${hours}h` : `in ${days}d`;
  if (hours > 0) return mins > 0 ? `in ${hours}h ${mins}m` : `in ${hours}h`;
  return `in ${mins}m`;
}

const timeFmt = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });
const dateFmt = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const yearFmt = new Intl.DateTimeFormat(undefined, { year: "numeric", month: "short", day: "numeric" });

function dayStart(t: number): number {
  const d = new Date(t);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/** A local time near `now`: `today 14:30`, `yesterday 09:00`, `tomorrow 09:00`,
 *  `Dec 23 14:30`, or with the year when it differs. */
export function clock(at: string, now: number): string {
  const when = new Date(at);
  const days = Math.round((dayStart(when.getTime()) - dayStart(now)) / 86_400_000);
  const time = timeFmt.format(when);
  if (days === 0) return `today ${time}`;
  if (days === -1) return `yesterday ${time}`;
  if (days === 1) return `tomorrow ${time}`;
  if (when.getFullYear() !== new Date(now).getFullYear()) return `${yearFmt.format(when)} ${time}`;
  return `${dateFmt.format(when)} ${time}`;
}

/** The link's expiry line: `Expires in 6d 23h · Dec 23 14:30` or `Never expires`. */
export function expiryLine(link: ShareLink, now: number): string {
  if (link.expires_at === null) return "Never expires. It works until you revoke it.";
  if (pastExpiryHere(link, now)) return `Expiry time reached (${clock(link.expires_at, now)}). Checking the link…`;
  return `Expires ${remaining(link.expires_at, now)} · ${clock(link.expires_at, now)}`;
}

/** When the link was made, and when Update shared version last changed
 *  what it shows: `Created today 09:00 · updated today 14:30`. */
export function historyLine(link: ShareLink, now: number): string {
  const created = `Created ${clock(link.created_at, now)}`;
  return link.updated_at ? `${created} · updated ${clock(link.updated_at, now)}` : created;
}

/** Why the last link stopped working, for the not-shared state. `canShare`:
 *  the file can get a new link (it is still on the bot host). */
export function endedLine(ended: ShareEnded, now: number, canShare = true): string {
  const what = ended.reason === "expired" ? "expired" : "was revoked";
  const line = `Your last link ${what} ${clock(ended.at, now)}.`;
  return canShare ? `${line} A new link gets a new address.` : line;
}
