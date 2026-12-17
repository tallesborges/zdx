import type { FeedbackSubmissionPayload } from "./annotate";
import type { SealedSecret, SecretDescriptor } from "./secretSeal";
import { isShareStatus, type ShareExpiry, type ShareStatus } from "./share";
import { tg } from "./telegram";
import type {
  ArtifactFeedbackResponse,
  ArtifactImageCopy,
  ArtifactVersion,
  ArtifactsResponse,
  GitDiffResponse,
  GitFileKind,
  GitResponse,
  GitScopeResponse,
  MonitorResponse,
  PromptPeak,
  ThreadListKind,
  ThreadListResponse,
  ThreadResponse,
  ThreadTrajectoryReport,
  UsageRequestDetail,
  UsageResponse,
  WorkersResponse,
  WorkspacesResponse,
} from "./types";

/**
 * All `/api/*` routes require `Authorization: tma <initData>` signed by the bot
 * token and belonging to an allowlisted Telegram user. Errors come back as
 * plain text, not JSON.
 */
export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
    this.name = "ApiError";
  }

  /** initData is only valid for an hour — the fix is reopening the Mini App. */
  get isAuth(): boolean {
    return this.status === 401 || this.status === 403;
  }
}

/**
 * Dev-only escape hatch: outside Telegram there is no signed initData, so paste
 * a real one into `.env.local` as ZDX_DEV_INIT_DATA to work against a live bot.
 */
const devInitData = import.meta.env.ZDX_DEV_INIT_DATA as string | undefined;

function authHeader(): string | null {
  const initData = tg?.initData || devInitData;
  return initData ? `tma ${initData}` : null;
}

async function get<T>(path: string, params: Record<string, string> = {}): Promise<T> {
  const auth = authHeader();
  if (!auth) {
    throw new ApiError("Open this from Telegram to authenticate.", 401);
  }

  const url = new URL(path, window.location.origin);
  for (const [k, v] of Object.entries(params)) url.searchParams.set(k, v);
  // The server sets no cache headers; make sure WebViews never serve a stale body.
  url.searchParams.set("t", String(Date.now()));

  const res = await fetch(url, {
    headers: { Authorization: auth },
    cache: "no-store",
  });

  if (!res.ok) {
    const body = (await res.text().catch(() => "")).trim();
    if (res.status === 401 || res.status === 403) {
      throw new ApiError("Telegram authorization expired. Close and reopen the Mini App.", res.status);
    }
    throw new ApiError(body || `Request failed (${res.status})`, res.status);
  }

  return (await res.json()) as T;
}

async function getBlob(path: string, params: Record<string, string> = {}): Promise<Blob> {
  return await (await getResponse(path, params)).blob();
}

async function getResponse(path: string, params: Record<string, string>): Promise<Response> {
  const auth = authHeader();
  if (!auth) {
    throw new ApiError("Open this from Telegram to authenticate.", 401);
  }

  const url = new URL(path, window.location.origin);
  for (const [k, v] of Object.entries(params)) url.searchParams.set(k, v);
  url.searchParams.set("t", String(Date.now()));

  const res = await fetch(url, {
    headers: { Authorization: auth },
    cache: "no-store",
  });

  if (!res.ok) {
    const body = (await res.text().catch(() => "")).trim();
    if (res.status === 401 || res.status === 403) {
      throw new ApiError("Telegram authorization expired. Close and reopen the Mini App.", res.status);
    }
    throw new ApiError(body || `Request failed (${res.status})`, res.status);
  }

  return res;
}

/** Reads the canonical copy's identity headers (`get_thread_artifact_image` in server.rs). */
async function getArtifactImage(id: string, path: string): Promise<ArtifactImageCopy> {
  const res = await getResponse(`/api/threads/${encodeURIComponent(id)}/artifacts/image`, { path });
  const header = (name: string) => res.headers.get(name) ?? "";
  const width = Number(header("x-zdx-canonical-width"));
  const height = Number(header("x-zdx-canonical-height"));
  const sourceWidth = Number(header("x-zdx-source-width"));
  const sourceHeight = Number(header("x-zdx-source-height"));
  const sourceSha256 = header("x-zdx-source-sha256");
  const canonicalSha256 = header("x-zdx-canonical-sha256");
  const hex = /^[0-9a-f]{64}$/;
  if (
    !hex.test(sourceSha256) ||
    !hex.test(canonicalSha256) ||
    !(width > 0) ||
    !(height > 0) ||
    !(sourceWidth > 0) ||
    !(sourceHeight > 0)
  ) {
    throw new ApiError("The image preview came without its identity. Reload and try again.", 502);
  }
  return { blob: await res.blob(), sourceSha256, canonicalSha256, width, height, sourceWidth, sourceHeight };
}

/**
 * The one write call. `submission_id` makes a retry after a lost response safe:
 * the server answers `duplicate` instead of queueing the feedback twice.
 */
async function postJson<T>(path: string, body: unknown): Promise<T> {
  const auth = authHeader();
  if (!auth) {
    throw new ApiError("Open this from Telegram to authenticate.", 401);
  }

  const res = await fetch(new URL(path, window.location.origin), {
    method: "POST",
    headers: { Authorization: auth, "Content-Type": "application/json" },
    cache: "no-store",
    body: JSON.stringify(body),
  });

  if (!res.ok) {
    const text = (await res.text().catch(() => "")).trim();
    if (res.status === 401) {
      throw new ApiError("Telegram authorization expired. Close and reopen the Mini App.", res.status);
    }
    if (res.status === 413) {
      throw new ApiError("The feedback is too large. Remove some attachments and try again.", res.status);
    }
    throw new ApiError(text || `Request failed (${res.status})`, res.status);
  }

  return (await res.json()) as T;
}

/**
 * Share routes: the gateway's answer is the link state (validated here, so a
 * broken answer never shows as a link). Errors keep the server's text, which
 * says what to do; after a failed write the sheet reads the state again.
 */
async function shareCall(path: string, artifactPath: string, body?: unknown): Promise<ShareStatus> {
  const auth = authHeader();
  if (!auth) {
    throw new ApiError("Open this from Telegram to authenticate.", 401);
  }
  const url = new URL(path, window.location.origin);
  url.searchParams.set("path", artifactPath);
  if (body === undefined) url.searchParams.set("t", String(Date.now()));
  const res = await fetch(url, {
    method: body === undefined ? "GET" : "POST",
    headers: body === undefined ? { Authorization: auth } : { Authorization: auth, "Content-Type": "application/json" },
    cache: "no-store",
    referrerPolicy: "no-referrer",
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) {
    const text = (await res.text().catch(() => "")).trim();
    if (res.status === 401) {
      throw new ApiError("Telegram authorization expired. Close and reopen the Mini App.", res.status);
    }
    throw new ApiError(text || `Request failed (${res.status})`, res.status);
  }
  const status: unknown = await res.json().catch(() => null);
  if (!isShareStatus(status)) {
    throw new ApiError("The server sent a link state this app cannot read. Reload and try again.", 502);
  }
  return status;
}

/**
 * The secret routes keep the server's text on 403: there it says the form
 * came from another request's link or an older opening, not that the
 * session expired. Nothing is cached and the body is never logged.
 */
async function secretCall<T>(path: string, body?: unknown): Promise<T> {
  const auth = authHeader();
  if (!auth) {
    throw new ApiError("Open this from its Telegram message.", 401);
  }
  const res = await fetch(new URL(path, window.location.origin), {
    method: body === undefined ? "GET" : "POST",
    headers: body === undefined ? { Authorization: auth } : { Authorization: auth, "Content-Type": "application/json" },
    cache: "no-store",
    referrerPolicy: "no-referrer",
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) {
    const text = (await res.text().catch(() => "")).trim();
    if (res.status === 401) {
      throw new ApiError("Telegram authorization expired. Open the request again from its Telegram message.", res.status);
    }
    throw new ApiError(text || `Request failed (${res.status})`, res.status);
  }
  return (await res.json()) as T;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value >= 100 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

export const api = {
  threads: async (kind: ThreadListKind = "all") => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) {
        return kind === "workers"
          ? { threads: demo.demoThreads.threads.filter((t) => t.is_worker) }
          : demo.demoThreads;
      }
    }
    return get<ThreadListResponse>("/api/threads", kind === "all" ? {} : { kind });
  },

  thread: async (id: string, after?: number) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoThread;
    }
    const params = after === undefined ? undefined : { after: String(after) };
    return get<ThreadResponse>(`/api/threads/${encodeURIComponent(id)}`, params);
  },

  trajectory: async (id: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      // A browser test can show another report through `window.__zdxDemoTrajectory`.
      if (demo.demoEnabled()) return demo.demoTrajectoryOverride() ?? demo.demoTrajectory;
    }
    return get<ThreadTrajectoryReport>(`/api/threads/${encodeURIComponent(id)}/trajectory`);
  },

  /** One model request a usage report's `peak` names: sizes and counts only.
   *  The whole locator must match; a stale one answers 404. */
  usageRequest: async (peak: PromptPeak) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoUsageRequest(peak);
    }
    return get<UsageRequestDetail>("/api/usage/request", {
      thread_id: peak.thread_id,
      line: String(peak.line),
      prompt_tokens: String(peak.prompt_tokens),
      ...(peak.day === null ? {} : { day: String(peak.day) }),
    });
  },

  workers: async (id: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoWorkers;
    }
    return get<WorkersResponse>(`/api/threads/${encodeURIComponent(id)}/workers`);
  },

  monitor: async () => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoMonitor;
    }
    return get<MonitorResponse>("/api/monitor");
  },

  workspaces: async () => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoWorkspaces;
    }
    return get<WorkspacesResponse>("/api/workspaces");
  },

  usage: async (days: number): Promise<UsageResponse> => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoUsage(days);
    }
    return get<UsageResponse>("/api/usage", { days: String(days) });
  },

  git: async (threadId: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoGit;
    }
    return get<GitResponse>("/api/git", { thread_id: threadId });
  },

  gitDiff: async (threadId: string, kind: GitFileKind, path: string, commit?: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return { ...demo.demoDiff, path, kind };
    }
    const params: Record<string, string> = { thread_id: threadId, kind, path };
    if (commit) params.commit = commit;
    return get<GitDiffResponse>("/api/git/diff", params);
  },

  gitScope: async (threadId: string, scope: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoScope;
    }
    return get<GitScopeResponse>("/api/git/scope", { thread_id: threadId, scope });
  },

  artifacts: async (id: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoArtifacts;
    }
    return get<ArtifactsResponse>(`/api/threads/${encodeURIComponent(id)}/artifacts`);
  },

  artifactBlob: async (id: string, path: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoArtifactBlob(path);
    }
    return getBlob(`/api/threads/${encodeURIComponent(id)}/artifacts/file`, { path });
  },

  /** The file's version now, without its bytes: an open viewer compares it
   *  with what it shows. A read of the bot host only, no Telegram call. */
  artifactVersion: async (id: string, path: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoArtifactVersion(path);
    }
    return get<ArtifactVersion>(`/api/threads/${encodeURIComponent(id)}/artifacts/version`, { path });
  },

  /**
   * The canonical copy of an image artifact: what the preview shows, what
   * marks are fractions of, and what the agent gets. `422` (an `ApiError`)
   * when the image cannot be annotated, with the reason.
   */
  artifactImage: async (id: string, path: string): Promise<ArtifactImageCopy> => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) {
        const copy = await demo.demoArtifactImage(path);
        if ("error" in copy) throw new ApiError(copy.error, 422);
        return copy;
      }
    }
    return getArtifactImage(id, path);
  },

  sendArtifactFeedback: async (id: string, payload: FeedbackSubmissionPayload) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoSendFeedback(payload);
    }
    return postJson<ArtifactFeedbackResponse>(`/api/threads/${encodeURIComponent(id)}/artifacts/feedback`, payload);
  },

  /** An HTML artifact's public link state, read from the share Worker now. */
  artifactShare: async (id: string, path: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoShare("status", path);
    }
    return shareCall(`/api/threads/${encodeURIComponent(id)}/artifacts/share`, path);
  },

  /** Publishes the bytes on screen (`sha256`) behind a new link. `412`: the
   *  file changed since it was opened. `409`: a link is already active. */
  createArtifactShare: async (id: string, path: string, req: { expires: ShareExpiry; sha256: string }) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoShare("create", path, req);
    }
    return shareCall(`/api/threads/${encodeURIComponent(id)}/artifacts/share/create`, path, req);
  },

  /** Replaces what `url`, the link on screen, shows with the bytes on screen
   *  (`sha256`); the address and expiry stay. `replaces` is the version the
   *  link showed. Only after the user confirms Update shared version. `412`:
   *  the file changed again. `409`: the link shows another version, ended,
   *  or was replaced. `501`: the share Worker is too old to update. */
  updateArtifactShare: async (id: string, path: string, req: { url: string; sha256: string; replaces: string }) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoShare("update", path, req);
    }
    return shareCall(`/api/threads/${encodeURIComponent(id)}/artifacts/share/update`, path, req);
  },

  /** Moves the expiry of `url`, the link on screen, to `expires` from now.
   *  `409` when that link ended or a newer one replaced it. */
  setArtifactShareExpiry: async (id: string, path: string, url: string, expires: ShareExpiry) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoShare("expiry", path, { expires, url });
    }
    return shareCall(`/api/threads/${encodeURIComponent(id)}/artifacts/share/expiry`, path, { expires, url });
  },

  /** Ends `url`, the link on screen; its snapshot is deleted. Safe to retry;
   *  `409` (nothing changed) when a newer link replaced it. */
  revokeArtifactShare: async (id: string, path: string, url: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoShare("revoke", path, { url });
    }
    return shareCall(`/api/threads/${encodeURIComponent(id)}/artifacts/share/revoke`, path, { url });
  },

  /** A pending secret request (`zdx secret fill`): what the form shows. */
  secretRequest: async (id: string) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoSecret(id);
    }
    return secretCall<SecretDescriptor>(`/api/secrets/${encodeURIComponent(id)}`);
  },

  /** The sealed values, or a denial, for the waiting helper. */
  answerSecret: async (id: string, answer: { sealed: SealedSecret } | { deny: true }) => {
    if (import.meta.env.DEV) {
      const demo = await import("./demo");
      if (demo.demoEnabled()) return demo.demoAnswerSecret(answer);
    }
    return secretCall<{ status: "answered" | "denied" }>(`/api/secrets/${encodeURIComponent(id)}/answer`, answer);
  },
};
