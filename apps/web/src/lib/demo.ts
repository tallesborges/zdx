/**
 * DEV-only fixtures.
 *
 * The Mini App can only talk to the real API with signed Telegram initData,
 * which makes iterating on transcript/diff rendering in a desktop browser
 * impossible. Appending `?demo=1` in a dev build serves these instead.
 *
 * Guarded by `import.meta.env.DEV`, so this module is dropped from production
 * bundles entirely.
 */
import type { FeedbackSubmissionPayload } from "./annotate";
import type { SealedSecret, SecretDescriptor } from "./secretSeal";
import type { ShareExpiry, ShareStatus } from "./share";
import type {
  ArtifactFeedbackResponse,
  ArtifactImageCopy,
  ArtifactVersion,
  ArtifactsResponse,
  CacheRollup,
  GitDiffResponse,
  GitResponse,
  GitScopeResponse,
  MonitorResponse,
  ProjectUsage,
  PromptPeak,
  RunUsage,
  ThreadListResponse,
  ThreadCache,
  ThreadResponse,
  ThreadTrajectoryReport,
  TrajectorySpan,
  UsageRequestDetail,
  UsageResponse,
  WorkersResponse,
  WorkspaceSetting,
  WorkspacesResponse,
} from "./types";

export function demoEnabled(): boolean {
  return import.meta.env.DEV && new URLSearchParams(window.location.search).has("demo");
}

export const demoScope: GitScopeResponse = {
  scope: "all",
  base: "e655104f491c3f59e6e358e5e00f1914538a5d22",
  base_ref: "master",
  ahead: 3,
  files: [
    { path: "apps/web/src/views/ChangesPane.svelte", status: "M" },
    { path: "apps/web/src/lib/api.ts", status: "M" },
    { path: "crates/zdx-bot/src/server.rs", status: "M" },
    { path: "apps/web/src/views/ThreadListView.svelte", status: "A" },
  ],
  untracked: ["apps/web/src/views/ThreadListView.svelte"],
};

export const demoThreads: ThreadListResponse = {
  threads: [
    {
      id: "telegram--1001234567890-topic-18012",
      title: "Svelte Mini App for the bot",
      root_path: "/Users/me/projects/personal/zdx",
      project: "zdx",
      age: "4m",
      telegram_link: "https://t.me/c/1234567890/18012",
      workers: { total: 5, running: 1, queued: 1, failed: 1, settled: 1, unknown: 1 },
      is_worker: false,
      run: {
        state: "tool",
        label: "bash: just ci-fast",
        started_at: "2026-09-20T17:16:00.000Z",
        turn_elapsed_secs: 38,
        seconds_since_activity: 1,
        seconds_since_heartbeat: 3,
        running_tools: 1,
        finished_tools: 1,
      },
    },
    {
      id: "6a1c0b52-2f4e-4c55-9a7e-0e3b6f1d9c21",
      title: "Fix flaky retry test",
      root_path: "/home/dev/projects/service-api",
      project: "service-api",
      age: "6m",
      telegram_link: null,
      workers: null,
      is_worker: true,
      run: null,
    },
    {
      id: "telegram--1002345678901-topic-412",
      title: "Remote config activates on restart",
      root_path: "/Users/me/projects/work/brevity-dozer",
      project: "brevity-dozer",
      age: "3h",
      telegram_link: "https://t.me/c/2345678901/412",
      workers: null,
      is_worker: false,
      run: null,
    },
    {
      id: "3d6f20e3-78d4-4d1f-9f8e-4d442f3bba31",
      title: "Rework the transcript wrapping",
      root_path: "/Users/me/projects/personal/zdx",
      project: "zdx",
      age: "2d",
      telegram_link: null,
      workers: null,
      is_worker: false,
      run: null,
    },
  ],
};

export const demoWorkers: WorkersResponse = {
  workers: [
    {
      thread_id: "telegram--1001234567890-topic-18101",
      title: "Fix flaky retry test",
      status: "running",
      live: true,
      queue_depth: 0,
      root_path: "/home/dev/projects/service-api",
      project: "service-api",
      run: {
        state: "tool",
        label: "bash: cargo test -p service-api --lib",
        started_at: "2026-09-20T17:13:00.000Z",
        turn_elapsed_secs: 192,
        seconds_since_activity: 4,
        seconds_since_heartbeat: 2,
        running_tools: 1,
        finished_tools: 0,
      },
      last_error: null,
      age: null,
      telegram_link: "https://t.me/c/1234567890/18101",
    },
    {
      thread_id: "telegram--1001234567890-topic-18102",
      title: "Wire retry budget config",
      status: "queued",
      live: true,
      queue_depth: 2,
      root_path: "/home/dev/projects/service-api",
      project: "service-api",
      run: null,
      last_error: null,
      age: null,
      telegram_link: null,
    },
    {
      thread_id: "telegram--1001234567890-topic-18103",
      title: "Migrate schema to v9",
      status: "failed",
      live: true,
      queue_depth: 0,
      root_path: "/home/dev/projects/service-api",
      project: "service-api",
      run: null,
      last_error: "migration aborted: lock held",
      age: null,
      telegram_link: null,
    },
    {
      thread_id: "telegram--1001234567890-topic-18104",
      title: "Add pagination to list endpoint",
      status: "completed",
      live: true,
      queue_depth: 0,
      root_path: "/home/dev/projects/service-api",
      project: "service-api",
      run: null,
      last_error: null,
      age: null,
      telegram_link: null,
    },
    {
      thread_id: "telegram--1001234567890-topic-18099",
      title: "Backfill search index",
      status: "unknown",
      live: false,
      queue_depth: 0,
      root_path: "/home/dev/projects/service-api",
      project: "service-api",
      run: null,
      last_error: null,
      age: "3h",
      telegram_link: null,
    },
  ],
};

const demoNow = Date.now();
const demoLiveInputAt = new Date(demoNow - 600_000).toISOString();
const demoWorkerPrompt = [
  "[Sent by the orchestrator in thread demo-orchestrator]",
  "",
  "User message:",
  "run the focused checks for the web app, and tell me which ones fail. If the build is slow, say how long each step took so I can see where the time goes. Also check that the timeline still reads well on a phone, and send me a screenshot of the Trajectory tab when you are done.",
  "",
  "Orchestrator instructions:",
  "- Only apps/web changed in this branch.",
  "- Do not commit or deploy.",
].join("\n");

/** Exact span boundaries `start`/`end` ms relative to `demoNow`. */
function demoSpanTimes(start: number, end: number) {
  return {
    timing: "exact" as const,
    started_at: new Date(demoNow + start).toISOString(),
    completed_at: new Date(demoNow + end).toISOString(),
    start_ms: demoNow + start,
    end_ms: demoNow + end,
    duration_ms: end - start,
    wall_ms: end - start,
  };
}
const demoLiveStartedAt = new Date(demoNow - 37_000).toISOString();

export const demoThread: ThreadResponse = {
  id: "telegram--1001234567890-topic-18012",
  title: "Svelte Mini App for the bot",
  total_messages: 5,
  total_events: 26,
  cursor: 26,
  partial: false,
  parent_thread_id: null,
  parent_title: null,
  worker_count: 5,
  telegram_link: "https://t.me/c/1234567890/18012",
  run: {
    state: "tool",
    label: "bash: just ci-fast",
    started_at: demoLiveInputAt,
    turn_elapsed_secs: 38,
    seconds_since_activity: 1,
    seconds_since_heartbeat: 3,
    running_tools: 1,
    finished_tools: 1,
  },
  activity: [
    {
      type: "message",
      sequence: 0,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:00.000Z",
      role: "user",
      speaker: "You",
      text: "lets build the mini app in svelte",
    },
    {
      type: "reasoning",
      sequence: 1,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:00.420Z",
      redacted: false,
      text: "The user wants a Svelte Mini App. I should ground the design in real token values rather than guessing, then scaffold apps/web without touching the working shell.",
    },
    {
      type: "usage",
      sequence: 2,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:01.980Z",
      input_tokens: 47200,
      output_tokens: 840,
      cache_read_tokens: 41000,
      cache_write_tokens: 6200,
      model: "claude-sonnet-4-6",
      provider: "anthropic",
      duration_ms: 1860,
      ttft_ms: 320,
      started_at: "2026-09-20T17:12:00.120Z",
      completed_at: "2026-09-20T17:12:01.980Z",
    },
    {
      type: "tool_use",
      sequence: 3,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:02.100Z",
      id: "toolu_01",
      name: "Grep",
      input: { pattern: "--diff-addition", path: "apps/web/src/app.css" },
    },
    {
      type: "tool_use",
      sequence: 4,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:02.100Z",
      id: "toolu_02",
      name: "Read",
      input: { file_path: "apps/web/src/app.css", offset: 27, limit: 4 },
    },
    {
      type: "tool_result",
      sequence: 5,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:02.750Z",
      tool_use_id: "toolu_01",
      ok: true,
      duration_ms: 650,
      started_at: "2026-09-20T17:12:02.100Z",
      completed_at: "2026-09-20T17:12:02.750Z",
      output: {
        ok: true,
        data: {
          matches: [
            {
              file: "apps/web/src/app.css",
              line_number: 57,
              text: "  --color-diff-add-bg: light-dark(#e9f5ed, #183323);",
            },
            {
              file: "apps/web/src/app.css",
              line_number: 58,
              text: "  --color-diff-add-fg: light-dark(#2f8052, #4ba86e);",
            },
          ],
          total_matches: 2,
          truncated: false,
        },
      },
      view: {
        body: {
          files: [
            {
              lines: [
                { line: 57, text: "  --color-diff-add-bg: light-dark(#e9f5ed, #183323);" },
                { line: 58, text: "  --color-diff-add-fg: light-dark(#2f8052, #4ba86e);" },
              ],
              path: "apps/web/src/app.css",
            },
          ],
          kind: "matches",
        },
        head: { kind: "search", pattern: "--diff-addition", scope: "apps/web/src/app.css" },
        hint: { bad: false, kind: "detail", text: "2 matches" },
        notes: [],
        outcome: "ok",
        status: [
          { bad: false, kind: "detail", text: "2 matches in 1 file" },
          { bad: false, kind: "duration", text: "650ms" },
        ],
      },
    },
    {
      type: "tool_result",
      sequence: 6,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:03.800Z",
      tool_use_id: "toolu_02",
      ok: true,
      duration_ms: 1700,
      started_at: "2026-09-20T17:12:02.100Z",
      completed_at: "2026-09-20T17:12:03.800Z",
      output: {
        ok: true,
        data: {
          file_path: "apps/web/src/app.css",
          content: "@theme {\n  --color-background: light-dark(#fafaf8, #0b0d0b);\n  --color-foreground: light-dark(#0b0d0b, #f6fff5);\n  --color-success: light-dark(#2f8052, #54b879);\n",
          offset: 27,
          lines_shown: 4,
          total_lines: 180,
          truncated: true,
          byte_limited: false,
          warning: "Showing lines 27-30 of 180. Use offset=31 to continue.",
        },
      },
      view: {
        body: {
          first_line: 27,
          kind: "code",
          text: "@theme {\n  --color-background: light-dark(#fafaf8, #0b0d0b);\n  --color-foreground: light-dark(#0b0d0b, #f6fff5);\n  --color-success: light-dark(#2f8052, #54b879);\n",
        },
        head: { kind: "path", path: "apps/web/src/app.css" },
        hint: { bad: false, kind: "detail", text: "lines 27-30 of 180" },
        notes: [],
        outcome: "ok",
        status: [
          { bad: false, kind: "detail", text: "lines 27-30 of 180" },
          { bad: false, kind: "duration", text: "1.7s" },
        ],
      },
    },
    {
      type: "usage",
      sequence: 7,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:05.200Z",
      input_tokens: 48213,
      output_tokens: 3120,
      cache_read_tokens: 41000,
      cache_write_tokens: 7200,
      model: "claude-sonnet-4-6",
      provider: "anthropic",
      duration_ms: 1350,
      ttft_ms: 240,
      started_at: "2026-09-20T17:12:03.850Z",
      completed_at: "2026-09-20T17:12:05.200Z",
    },
    {
      type: "message",
      sequence: 8,
      time: "5:12 PM",
      ts: "2026-09-20T17:12:05.220Z",
      role: "assistant",
      speaker: "Z",
      text: "I recovered the **real** token system and verified the palette in parallel.",
      artifacts: [
        {
          name: "provider-comparison.html",
          path: "/Users/me/.zdx/artifacts/threads/demo/provider-comparison.html",
          mime: "text/html",
          kind: "html",
          size_bytes: 48210,
          exists: true,
        },
      ],
    },
    {
      type: "message",
      sequence: 9,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:00Z",
      role: "user",
      speaker: "You",
      text: "run the old build once more",
    },
    {
      type: "tool_use",
      sequence: 10,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:01Z",
      id: "toolu_legacy",
      name: "Bash",
      input: { command: "bun run build" },
    },
    {
      type: "tool_result",
      sequence: 11,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:10Z",
      tool_use_id: "toolu_legacy",
      ok: true,
      duration_ms: 8530,
      output: {
        ok: true,
        data: {
          stdout: "",
          stderr: "error during build:\nCould not resolve entry module \"@codemirror/view\".\n",
          exit_code: 1,
          timed_out: false,
          stdout_truncated: false,
          stderr_truncated: false,
          stdout_total_bytes: 0,
          stderr_total_bytes: 71,
        },
      },
      view: {
        body: {
          kind: "streams",
          streams: [
            {
              name: "stderr",
              text: "error during build:\nCould not resolve entry module \"@codemirror/view\".\n",
            },
          ],
        },
        head: { command: "bun run build", kind: "shell" },
        hint: { bad: true, kind: "detail", text: "exit 1" },
        notes: [],
        outcome: "failed",
        status: [
          { bad: true, kind: "outcome", text: "exit 1" },
          { bad: false, kind: "detail", text: "71 B" },
          { bad: false, kind: "duration", text: "8.5s" },
        ],
      },
    },
    {
      type: "tool_use",
      sequence: 12,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:11Z",
      id: "toolu_sed",
      name: "Bash",
      input: {
        command: "cd /Users/me/projects/demo-os && sed -n '50,60p' scripts/run.sh | grep -n setsid",
      },
    },
    {
      type: "tool_result",
      sequence: 13,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:12Z",
      tool_use_id: "toolu_sed",
      ok: true,
      duration_ms: 62,
      output: {
        ok: true,
        data: {
          exit_code: 0,
          stderr: "",
          stderr_total_bytes: 0,
          stderr_truncated: false,
          stdout: "54:  setsid sh \"$SELF\" __session < /dev/null > \"$RT/session.out\" 2>&1 9>&- &\n",
          stdout_total_bytes: 81,
          stdout_truncated: false,
          timed_out: false,
        },
      },
      view: {
        body: {
          kind: "streams",
          streams: [
            {
              name: "stdout",
              text: "54:  setsid sh \"$SELF\" __session < /dev/null > \"$RT/session.out\" 2>&1 9>&- &\n",
            },
          ],
        },
        head: {
          command: "sed -n '50,60p' scripts/run.sh | grep -n setsid",
          cwd: "/Users/me/projects/demo-os",
          kind: "shell",
        },
        hint: { bad: false, kind: "detail", text: "1 line" },
        notes: [],
        outcome: "ok",
        status: [
          { bad: false, kind: "outcome", text: "exit 0" },
          { bad: false, kind: "detail", text: "81 B" },
          { bad: false, kind: "duration", text: "62ms" },
        ],
      },
    },
    {
      type: "tool_use",
      sequence: 14,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:13Z",
      id: "toolu_slow",
      name: "Bash",
      input: { command: "cargo test -p demo-core", timeout_secs: 120 },
    },
    {
      type: "tool_result",
      sequence: 15,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:14Z",
      tool_use_id: "toolu_slow",
      ok: true,
      duration_ms: 120040,
      output: {
        ok: true,
        data: {
          exit_code: -1,
          timed_out: true,
          stdout: "running 48 tests\ntest parse::empty ... ok\ntest parse::nested ... ok\n",
          stderr: "Command was stopped after 120 seconds, together with its process group, by the timeout_secs you set. The output above is partial.\n",
          stdout_truncated: false,
          stderr_truncated: false,
          stdout_total_bytes: 71,
          stderr_total_bytes: 140,
        },
      },
      view: {
        body: {
          kind: "streams",
          streams: [
            {
              name: "stdout",
              text: "running 48 tests\ntest parse::empty ... ok\ntest parse::nested ... ok\n",
            },
            {
              name: "stderr",
              text: "Command was stopped after 120 seconds, together with its process group, by the timeout_secs you set. The output above is partial.\n",
            },
          ],
        },
        head: { command: "cargo test -p demo-core", kind: "shell" },
        hint: { bad: true, kind: "detail", text: "timed out" },
        notes: ["The command timed out and was stopped. Its output is partial."],
        outcome: "timed_out",
        status: [
          { bad: true, kind: "outcome", text: "timed out" },
          { bad: false, kind: "detail", text: "211 B" },
          { bad: false, kind: "duration", text: "2m 0s" },
        ],
      },
    },
    {
      type: "tool_use",
      sequence: 16,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:15Z",
      id: "toolu_edit",
      name: "Edit",
      input: {
        file_path: "apps/web/src/components/ToolLine.svelte",
        old_string: "  .line {\n    padding: 0.15rem 0;\n    font-size: 0.8125rem;",
        new_string: "  .line {\n    padding: 0.2rem 0;\n    font-size: 0.8125rem;",
      },
    },
    {
      type: "tool_result",
      sequence: 17,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:16Z",
      tool_use_id: "toolu_edit",
      ok: true,
      duration_ms: 18,
      output: {
        ok: true,
        data: { file_path: "apps/web/src/components/ToolLine.svelte", replacements: 1 },
      },
      view: {
        body: {
          additions: 1,
          deletions: 1,
          kind: "diff",
          lines: [
            { op: "ctx", text: "  .line {" },
            { op: "del", text: "    padding: 0.15rem 0;" },
            { op: "add", text: "    padding: 0.2rem 0;" },
            { op: "ctx", text: "    font-size: 0.8125rem;" },
          ],
        },
        head: { kind: "path", path: "apps/web/src/components/ToolLine.svelte" },
        notes: [],
        outcome: "ok",
        status: [
          { bad: false, kind: "detail", text: "1 replacement" },
          { bad: false, kind: "duration", text: "18ms" },
        ],
      },
    },
    {
      type: "tool_use",
      sequence: 18,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:17Z",
      id: "toolu_sub",
      name: "Invoke_Subagent",
      input: {
        subagent: "explorer",
        prompt: "Find where the Mini App renders tool results and list the files involved.",
      },
    },
    {
      type: "tool_result",
      sequence: 19,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:18Z",
      tool_use_id: "toolu_sub",
      ok: true,
      duration_ms: 41200,
      output: {
        ok: true,
        data: {
          result: "The detail view lives in `ToolDetail.svelte`. Rows come from `ToolLine.svelte`, and `transcript.ts` pairs calls with results.",
          child_thread_id: "5f2c9a1e-demo-child",
        },
      },
      view: {
        body: {
          kind: "markdown",
          text: "The detail view lives in `ToolDetail.svelte`. Rows come from `ToolLine.svelte`, and `transcript.ts` pairs calls with results.",
        },
        head: {
          agent: "explorer",
          kind: "prompt",
          prompt: "Find where the Mini App renders tool results and list the files involved.",
        },
        notes: [],
        outcome: "ok",
        status: [{ bad: false, kind: "duration", text: "41.2s" }],
        thread_id: "5f2c9a1e-demo-child",
      },
    },
    {
      type: "tool_use",
      sequence: 20,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:19Z",
      id: "toolu_miss",
      name: "Read",
      input: { file_path: "apps/web/src/missing.ts" },
    },
    {
      type: "tool_result",
      sequence: 21,
      time: "5:14 PM",
      ts: "2026-08-30T17:14:20Z",
      tool_use_id: "toolu_miss",
      ok: false,
      duration_ms: 3,
      output: {
        ok: false,
        error: { code: "not_found", message: "File not found: apps/web/src/missing.ts" },
      },
      view: {
        body: { code: "not_found", kind: "error", message: "File not found: apps/web/src/missing.ts" },
        head: { kind: "path", path: "apps/web/src/missing.ts" },
        hint: { bad: true, kind: "detail", text: "not_found" },
        notes: [],
        outcome: "failed",
        status: [
          { bad: true, kind: "outcome", text: "failed" },
          { bad: false, kind: "duration", text: "3ms" },
        ],
      },
    },
    {
      type: "usage",
      sequence: 22,
      time: "5:15 PM",
      ts: "2026-08-30T17:15:00Z",
      input_tokens: 48213,
      output_tokens: 3120,
      cache_read_tokens: 41000,
      cache_write_tokens: 7200,
      model: "claude-sonnet-4-6",
      provider: "anthropic",
      duration_ms: 12400,
      ttft_ms: 780,
    },
    {
      type: "message",
      sequence: 23,
      time: "5:15 PM",
      ts: "2026-08-30T17:15:01Z",
      role: "assistant",
      speaker: "Z",
      text: "The legacy build failed before timing spans were recorded.",
    },
    {
      type: "notice",
      sequence: 24,
      time: "5:15 PM",
      ts: "2026-09-20T17:15:01.000Z",
      kind: "output_limit",
      message: "Generation stopped at the output token limit, so this answer may be incomplete.",
    },
    {
      type: "message",
      sequence: 25,
      time: "5:16 PM",
      ts: demoLiveInputAt,
      role: "user",
      speaker: "You",
      text: demoWorkerPrompt,
    },
    {
      type: "tool_running",
      sequence: 26,
      time: "5:16 PM",
      ts: demoLiveStartedAt,
      started_at: demoLiveStartedAt,
      id: "toolu_02b",
      name: "read",
      summary: "justfile",
      input: { path: "justfile" },
      output_tail: "",
      running_for: "0s",
      completed_at: demoLiveStartedAt,
      ok: true,
      duration_ms: 40,
      view: {
        body: { kind: "empty" },
        head: { kind: "path", path: "justfile" },
        notes: [],
        outcome: "pending",
        status: [],
      },
    },
    {
      type: "tool_running",
      sequence: 27,
      time: "5:16 PM",
      ts: demoLiveStartedAt,
      started_at: demoLiveStartedAt,
      id: "toolu_03",
      name: "bash",
      summary: "just ci-fast",
      input: { command: "just ci-fast" },
      output_tail: "    Checking zdx-bot v0.10.0\n    Checking zdx-cli v0.10.0",
      running_for: "37s",
      view: {
        body: { kind: "empty" },
        head: { command: "just ci-fast", kind: "shell" },
        notes: [],
        outcome: "pending",
        status: [],
      },
    },
  ],
};

export const demoTrajectory: ThreadTrajectoryReport = {
  source_event_count: 28,
  observed_at: new Date(demoNow).toISOString(),
  measured: 22,
  total: 22,
  exact: 15,
  active_wall_ms: 500_610,
  span_work_ms: 501_260,
  concurrent_work_ms: 650,
  has_unavailable: false,
  bottlenecks: [
    {
      key: "tool:3:202:toolu_long",
      kind: "tool",
      turn: 3,
      label: "bash",
      detail: "cargo test -p demo-core --release",
      status: "ok",
      timing: "exact",
      duration_ms: 390_300,
    },
    {
      key: "tool:2:14:toolu_slow",
      kind: "tool",
      turn: 2,
      label: "bash",
      detail: "cargo test -p demo-core",
      status: "failed",
      timing: "duration",
      duration_ms: 120_040,
    },
    {
      key: "tool:2:18:toolu_sub",
      kind: "tool",
      turn: 2,
      label: "invoke_subagent",
      detail: "Find where the Mini App renders tool results",
      status: "ok",
      timing: "duration",
      duration_ms: 41_200,
    },
    {
      key: "tool:3:27:toolu_03",
      kind: "tool",
      turn: 3,
      label: "bash",
      detail: "just ci-fast",
      status: "running",
      timing: "exact",
      duration_ms: 37_000,
    },
    {
      key: "model:2:22",
      kind: "model",
      turn: 2,
      label: "Request 1",
      detail: "anthropic:claude-sonnet-4-6",
      status: "ok",
      timing: "duration",
      duration_ms: 12_400,
    },
    {
      key: "tool:2:10:toolu_legacy",
      kind: "tool",
      turn: 2,
      label: "bash",
      detail: "bun run build",
      status: "failed",
      timing: "duration",
      duration_ms: 8_530,
    },
    {
      key: "model:1:2",
      kind: "model",
      turn: 1,
      label: "Request 1",
      detail: "anthropic:claude-sonnet-4-6",
      status: "ok",
      timing: "exact",
      duration_ms: 1_860,
    },
    {
      key: "tool:1:4:toolu_02",
      kind: "tool",
      turn: 1,
      label: "read",
      detail: "apps/web/src/app.css",
      status: "ok",
      timing: "exact",
      duration_ms: 1_700,
    },
    {
      key: "model:1:7",
      kind: "model",
      turn: 1,
      label: "Request 2",
      detail: "anthropic:claude-sonnet-4-6",
      status: "ok",
      timing: "exact",
      duration_ms: 1_350,
    },
    {
      key: "tool:1:3:toolu_01",
      kind: "tool",
      turn: 1,
      label: "grep",
      detail: "app.css",
      status: "ok",
      timing: "exact",
      duration_ms: 650,
    },
    {
      key: "tool:2:12:toolu_sed",
      kind: "tool",
      turn: 2,
      label: "bash",
      detail: "sed -n '50,60p' scripts/run.sh | grep -n setsid",
      status: "ok",
      timing: "duration",
      duration_ms: 62,
    },
    {
      key: "tool:2:16:toolu_edit",
      kind: "tool",
      turn: 2,
      label: "edit",
      detail: "apps/web/src/components/ToolLine.svelte",
      status: "ok",
      timing: "duration",
      duration_ms: 18,
    },
    {
      key: "tool:2:20:toolu_miss",
      kind: "tool",
      turn: 2,
      label: "read",
      detail: "apps/web/src/missing.ts",
      status: "failed",
      timing: "duration",
      duration_ms: 3,
    },
  ],
  turns: [
    {
      index: 1,
      input: {
        sequence: 0,
        ts: "2026-09-20T17:12:00.000Z",
        text: "lets build the mini app in svelte",
      },
      timing: "exact",
      measured: 4,
      total: 4,
      domain_start_ms: Date.parse("2026-09-20T17:12:00.000Z"),
      domain_end_ms: Date.parse("2026-09-20T17:12:05.200Z"),
      elapsed_ms: 5_200,
      active_wall_ms: 4_910,
      span_work_ms: 5_560,
      concurrent_work_ms: 650,
      model_tracks: 1,
      tool_tracks: 2,
      spans: [
        {
          key: "input:0",
          kind: "input",
          lane: "input",
          turn: 1,
          sequence: 0,
          label: "Input",
          detail: "lets build the mini app in svelte",
          status: "ok",
          timing: "exact",
          started_at: "2026-09-20T17:12:00.000Z",
          start_ms: Date.parse("2026-09-20T17:12:00.000Z"),
          end_ms: Date.parse("2026-09-20T17:12:00.000Z"),
          duration_ms: 0,
          wall_ms: 0,
          track: 0,
        },
        {
          key: "model:1:2",
          kind: "model",
          lane: "model",
          turn: 1,
          sequence: 2,
          label: "Request 1",
          detail: "anthropic:claude-sonnet-4-6",
          status: "ok",
          timing: "exact",
          started_at: "2026-09-20T17:12:00.120Z",
          completed_at: "2026-09-20T17:12:01.980Z",
          start_ms: Date.parse("2026-09-20T17:12:00.120Z"),
          end_ms: Date.parse("2026-09-20T17:12:01.980Z"),
          duration_ms: 1_860,
          wall_ms: 1_860,
          track: 0,
          model: "claude-sonnet-4-6",
          provider: "anthropic",
          ttft_ms: 320,
          input_tokens: 3,
          output_tokens: 840,
          cache_read_tokens: 0,
          cache_write_tokens: 38_400,
        },
        {
          key: "tool:1:3:toolu_01",
          kind: "tool",
          lane: "tools",
          turn: 1,
          sequence: 3,
          result_sequence: 5,
          tool_use_id: "toolu_01",
          label: "grep",
          detail: "app.css",
          status: "ok",
          timing: "exact",
          started_at: "2026-09-20T17:12:02.100Z",
          completed_at: "2026-09-20T17:12:02.750Z",
          start_ms: Date.parse("2026-09-20T17:12:02.100Z"),
          end_ms: Date.parse("2026-09-20T17:12:02.750Z"),
          duration_ms: 650,
          wall_ms: 650,
          track: 0,
        },
        {
          key: "tool:1:4:toolu_02",
          kind: "tool",
          lane: "tools",
          turn: 1,
          sequence: 4,
          result_sequence: 6,
          tool_use_id: "toolu_02",
          label: "read",
          detail: "apps/web/src/app.css",
          status: "ok",
          timing: "exact",
          started_at: "2026-09-20T17:12:02.100Z",
          completed_at: "2026-09-20T17:12:03.800Z",
          start_ms: Date.parse("2026-09-20T17:12:02.100Z"),
          end_ms: Date.parse("2026-09-20T17:12:03.800Z"),
          duration_ms: 1_700,
          wall_ms: 1_700,
          track: 1,
        },
        {
          key: "model:1:7",
          kind: "model",
          lane: "model",
          turn: 1,
          sequence: 7,
          label: "Request 2",
          detail: "anthropic:claude-sonnet-4-6",
          status: "ok",
          timing: "exact",
          started_at: "2026-09-20T17:12:03.850Z",
          completed_at: "2026-09-20T17:12:05.200Z",
          start_ms: Date.parse("2026-09-20T17:12:03.850Z"),
          end_ms: Date.parse("2026-09-20T17:12:05.200Z"),
          duration_ms: 1_350,
          wall_ms: 1_350,
          track: 0,
          model: "claude-sonnet-4-6",
          provider: "anthropic",
          ttft_ms: 240,
          input_tokens: 3,
          output_tokens: 3_120,
          cache_read_tokens: 38_400,
          cache_write_tokens: 2_100,
        },
      ],
    },
    {
      index: 2,
      input: {
        sequence: 9,
        ts: "2026-08-30T17:14:00Z",
        text: "run the old build once more",
      },
      timing: "legacy",
      measured: 7,
      total: 7,
      model_tracks: 1,
      tool_tracks: 1,
      spans: [
        {
          key: "input:9",
          kind: "input",
          lane: "input",
          turn: 2,
          sequence: 9,
          label: "Input",
          detail: "run the old build once more",
          status: "ok",
          timing: "unavailable",
          started_at: "2026-08-30T17:14:00Z",
          duration_ms: 0,
          wall_ms: 0,
          track: 0,
        },
        {
          key: "tool:2:10:toolu_legacy",
          kind: "tool",
          lane: "tools",
          turn: 2,
          sequence: 10,
          result_sequence: 11,
          tool_use_id: "toolu_legacy",
          label: "bash",
          detail: "bun run build",
          status: "failed",
          timing: "duration",
          duration_ms: 8_530,
          track: 0,
        },
        {
          key: "tool:2:12:toolu_sed",
          kind: "tool",
          lane: "tools",
          turn: 2,
          sequence: 12,
          result_sequence: 13,
          tool_use_id: "toolu_sed",
          label: "bash",
          detail: "sed -n '50,60p' scripts/run.sh | grep -n setsid",
          status: "ok",
          timing: "duration",
          duration_ms: 62,
          track: 0,
        },
        {
          key: "tool:2:14:toolu_slow",
          kind: "tool",
          lane: "tools",
          turn: 2,
          sequence: 14,
          result_sequence: 15,
          tool_use_id: "toolu_slow",
          label: "bash",
          detail: "cargo test -p demo-core",
          status: "failed",
          timing: "duration",
          duration_ms: 120_040,
          track: 0,
        },
        {
          key: "tool:2:16:toolu_edit",
          kind: "tool",
          lane: "tools",
          turn: 2,
          sequence: 16,
          result_sequence: 17,
          tool_use_id: "toolu_edit",
          label: "edit",
          detail: "apps/web/src/components/ToolLine.svelte",
          status: "ok",
          timing: "duration",
          duration_ms: 18,
          track: 0,
        },
        {
          key: "tool:2:18:toolu_sub",
          kind: "tool",
          lane: "tools",
          turn: 2,
          sequence: 18,
          result_sequence: 19,
          tool_use_id: "toolu_sub",
          label: "invoke_subagent",
          detail: "Find where the Mini App renders tool results",
          status: "ok",
          timing: "duration",
          duration_ms: 41_200,
          track: 0,
        },
        {
          key: "tool:2:20:toolu_miss",
          kind: "tool",
          lane: "tools",
          turn: 2,
          sequence: 20,
          result_sequence: 21,
          tool_use_id: "toolu_miss",
          label: "read",
          detail: "apps/web/src/missing.ts",
          status: "failed",
          timing: "duration",
          duration_ms: 3,
          track: 0,
        },
        {
          key: "model:2:22",
          kind: "model",
          lane: "model",
          turn: 2,
          sequence: 22,
          label: "Request 1",
          detail: "anthropic:claude-sonnet-4-6",
          status: "ok",
          timing: "duration",
          duration_ms: 12_400,
          ttft_ms: 780,
          track: 0,
          model: "claude-sonnet-4-6",
          provider: "anthropic",
          input_tokens: 3,
          output_tokens: 3_120,
          cache_read_tokens: 0,
          cache_write_tokens: 41_200,
        },
      ],
    },
    {
      index: 3,
      input: { sequence: 25, ts: demoLiveInputAt, text: demoWorkerPrompt },
      timing: "exact",
      measured: 11,
      total: 11,
      domain_start_ms: Date.parse(demoLiveInputAt),
      domain_end_ms: demoNow,
      elapsed_ms: 600_000,
      active_wall_ms: 495_700,
      span_work_ms: 495_700,
      concurrent_work_ms: 0,
      model_tracks: 1,
      tool_tracks: 1,
      spans: [
        {
          key: "input:25",
          kind: "input",
          lane: "input",
          turn: 3,
          sequence: 25,
          label: "Input",
          detail: "[Sent by the orchestrator in thread demo-orchestrator] User message: run the focused checks for t…",
          status: "ok",
          timing: "exact",
          started_at: demoLiveInputAt,
          start_ms: Date.parse(demoLiveInputAt),
          end_ms: Date.parse(demoLiveInputAt),
          duration_ms: 0,
          wall_ms: 0,
          track: 0,
        },
        {
          key: "model:3:201",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 201,
          label: "Request 1",
          detail: "anthropic:claude-sonnet-4-6",
          status: "ok",
          ...demoSpanTimes(-599_600, -595_400),
          track: 0,
          model: "claude-sonnet-4-6",
          provider: "anthropic",
          ttft_ms: 350,
          input_tokens: 3,
          output_tokens: 620,
          cache_read_tokens: 41_200,
          cache_write_tokens: 1_900,
        },
        {
          key: "tool:3:202:toolu_long",
          kind: "tool",
          lane: "tools",
          turn: 3,
          sequence: 202,
          result_sequence: 202,
          tool_use_id: "toolu_long",
          label: "bash",
          detail: "cargo test -p demo-core --release",
          status: "ok",
          ...demoSpanTimes(-595_300, -205_000),
          track: 0,
        },
        {
          key: "model:3:203",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 203,
          label: "Request 2",
          detail: "anthropic:claude-sonnet-4-6",
          status: "ok",
          ...demoSpanTimes(-204_900, -200_100),
          track: 0,
          model: "claude-sonnet-4-6",
          provider: "anthropic",
          ttft_ms: 1_900,
          input_tokens: 3,
          output_tokens: 480,
          cache_read_tokens: 0,
          cache_write_tokens: 44_600,
        },
        {
          key: "tool:3:204:toolu_big",
          kind: "tool",
          lane: "tools",
          turn: 3,
          sequence: 204,
          result_sequence: 204,
          tool_use_id: "toolu_big",
          label: "read",
          detail: "target/test-report.json",
          status: "ok",
          ...demoSpanTimes(-200_000, -199_900),
          track: 0,
        },
        {
          key: "model:3:205",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 205,
          label: "Request 3",
          detail: "anthropic:claude-sonnet-4-6",
          status: "ok",
          ...demoSpanTimes(-199_800, -193_600),
          track: 0,
          model: "claude-sonnet-4-6",
          provider: "anthropic",
          ttft_ms: 410,
          input_tokens: 3,
          output_tokens: 350,
          cache_read_tokens: 44_600,
          cache_write_tokens: 23_800,
        },
        {
          key: "model:3:207",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 207,
          label: "Request 4",
          detail: "anthropic:claude-sonnet-4-6",
          status: "ok",
          ...demoSpanTimes(-193_500, -188_000),
          track: 0,
          model: "claude-sonnet-4-6",
          provider: "anthropic",
          ttft_ms: 380,
          input_tokens: 3,
          output_tokens: 1_240,
          cache_read_tokens: 68_400,
          cache_write_tokens: 2_300,
        },
        {
          key: "model:3:208",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 208,
          label: "Request 5",
          detail: "openai-codex:gpt-5.1-codex",
          status: "ok",
          ...demoSpanTimes(-187_900, -180_200),
          track: 0,
          model: "gpt-5.1-codex",
          provider: "openai-codex",
          ttft_ms: 2_300,
          input_tokens: 72_100,
          output_tokens: 410,
          cache_read_tokens: 0,
          cache_write_tokens: 0,
        },
        {
          key: "model:3:209",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 209,
          label: "Request 6",
          detail: "openai-codex:gpt-5.1-codex",
          status: "ok",
          ...demoSpanTimes(-180_100, -175_000),
          track: 0,
          model: "gpt-5.1-codex",
          provider: "openai-codex",
          ttft_ms: 600,
          input_tokens: 1_250,
          output_tokens: 520,
          cache_read_tokens: 71_680,
          cache_write_tokens: 0,
        },
        {
          key: "model:3:210",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 210,
          label: "Request 7",
          detail: "openrouter:moonshotai/kimi-k2",
          status: "ok",
          ...demoSpanTimes(-174_900, -160_000),
          track: 0,
          model: "moonshotai/kimi-k2",
          provider: "openrouter",
          ttft_ms: 1_100,
          input_tokens: 74_900,
          output_tokens: 380,
          cache_read_tokens: 0,
          cache_write_tokens: 0,
        },
        {
          key: "model:3:211",
          kind: "model",
          lane: "model",
          turn: 3,
          sequence: 211,
          label: "Request 8",
          detail: "openrouter:moonshotai/kimi-k2",
          status: "ok",
          ...demoSpanTimes(-159_900, -140_000),
          track: 0,
          model: "moonshotai/kimi-k2",
          provider: "openrouter",
          ttft_ms: 900,
          input_tokens: 75_600,
          output_tokens: 290,
          cache_read_tokens: 0,
          cache_write_tokens: 0,
        },
        {
          key: "tool:3:27:toolu_03",
          kind: "tool",
          lane: "tools",
          turn: 3,
          sequence: 27,
          tool_use_id: "toolu_03",
          label: "bash",
          detail: "just ci-fast",
          status: "running",
          timing: "exact",
          started_at: demoLiveStartedAt,
          start_ms: Date.parse(demoLiveStartedAt),
          end_ms: demoNow,
          wall_ms: 37_000,
          track: 0,
          live_input: { command: "just ci-fast" },
          live_output_tail: "Checking zdx-bot v0.11.0",
        },
      ],
    },
  ],
};

/**
 * Cache and cost facts the engine derives (`thread_trajectory::cache`), as it
 * would for the demo spans: generated from the same rules, pasted as data.
 */
const demoSpanCache: Record<string, Pick<TrajectorySpan, "cache" | "cost">> = {
  "model:1:2": {
    cache: {
      data: "reported",
      reporting: "reads_and_writes",
      prompt_tokens: 38403,
      hit_ratio: 0.0,
      context_fill: 0.192015,
      ttl_secs: 300,
      model_switch: false,
      prefix_key: "pfx-7c21e09ab4d3",
      flags: [
        "cold_start"
      ],
      causes: [
        "first_request"
      ]
    },
    cost: {
      usd: 0.156609,
      cache_savings_usd: 0.0,
      subscription: false
    }
  },
  "model:1:7": {
    cache: {
      data: "reported",
      reporting: "reads_and_writes",
      prompt_tokens: 40503,
      hit_ratio: 0.948078,
      context_fill: 0.202515,
      ttl_secs: 300,
      model_switch: false,
      previous_key: "model:1:2",
      idle_gap_ms: 1870,
      cache_age_ms: 3410,
      ttl_expired: false,
      prefix_changed: false,
      expected_read_tokens: 38400,
      prefix_key: "pfx-7c21e09ab4d3",
      flags: [],
      causes: []
    },
    cost: {
      usd: 0.066204,
      cache_savings_usd: 0.10368,
      subscription: false
    }
  },
  "model:2:22": {
    cache: {
      data: "reported",
      reporting: "reads_and_writes",
      prompt_tokens: 41203,
      hit_ratio: 0.0,
      context_fill: 0.206015,
      ttl_secs: 300,
      model_switch: false,
      previous_key: "model:1:7",
      prefix_changed: true,
      expected_read_tokens: 40500,
      read_shortfall_tokens: 40500,
      prefix_key: "pfx-91b0f2c6e8a5",
      flags: [
        "cache_lost"
      ],
      causes: [
        "prefix_changed",
        "ttl_unknown"
      ]
    },
    cost: {
      usd: 0.201309,
      cache_savings_usd: 0.0,
      shortfall_usd: 0.139725,
      subscription: false
    }
  },
  "model:3:201": {
    cache: {
      data: "reported",
      reporting: "reads_and_writes",
      prompt_tokens: 43103,
      hit_ratio: 0.95585,
      context_fill: 0.215515,
      ttl_secs: 300,
      model_switch: false,
      previous_key: "model:2:22",
      prefix_changed: false,
      expected_read_tokens: 41200,
      prefix_key: "pfx-91b0f2c6e8a5",
      flags: [],
      causes: []
    },
    cost: {
      usd: 0.028794,
      cache_savings_usd: 0.11124,
      subscription: false
    }
  },
  "model:3:203": {
    cache: {
      data: "reported",
      reporting: "reads_and_writes",
      prompt_tokens: 44603,
      hit_ratio: 0.0,
      context_fill: 0.223015,
      ttl_secs: 300,
      model_switch: false,
      previous_key: "model:3:201",
      idle_gap_ms: 390500,
      cache_age_ms: 394350,
      ttl_expired: true,
      prefix_changed: false,
      expected_read_tokens: 43100,
      read_shortfall_tokens: 43100,
      prefix_key: "pfx-91b0f2c6e8a5",
      flags: [
        "miss_after_idle"
      ],
      causes: [
        "ttl_expired"
      ]
    },
    cost: {
      usd: 0.174459,
      cache_savings_usd: 0.0,
      shortfall_usd: 0.148695,
      subscription: false
    }
  },
  "model:3:205": {
    cache: {
      data: "reported",
      reporting: "reads_and_writes",
      prompt_tokens: 68403,
      hit_ratio: 0.652018,
      context_fill: 0.342015,
      ttl_secs: 300,
      model_switch: false,
      previous_key: "model:3:203",
      idle_gap_ms: 300,
      cache_age_ms: 3200,
      ttl_expired: false,
      prefix_changed: false,
      expected_read_tokens: 44600,
      prefix_key: "pfx-91b0f2c6e8a5",
      flags: [
        "write_spike"
      ],
      causes: []
    },
    cost: {
      usd: 0.107889,
      cache_savings_usd: 0.12042,
      subscription: false
    }
  },
  "model:3:207": {
    cache: {
      data: "reported",
      reporting: "reads_and_writes",
      prompt_tokens: 70703,
      hit_ratio: 0.967427,
      context_fill: 0.353515,
      ttl_secs: 300,
      model_switch: false,
      previous_key: "model:3:205",
      idle_gap_ms: 100,
      cache_age_ms: 5890,
      ttl_expired: false,
      prefix_changed: false,
      expected_read_tokens: 68400,
      prefix_key: "pfx-91b0f2c6e8a5",
      flags: [],
      causes: []
    },
    cost: {
      usd: 0.047754,
      cache_savings_usd: 0.18468,
      subscription: false
    }
  },
  "model:3:208": {
    cache: {
      data: "reported",
      reporting: "reads",
      prompt_tokens: 72100,
      hit_ratio: 0.0,
      context_fill: 0.18025,
      model_switch: true,
      previous_key: "model:3:207",
      idle_gap_ms: 100,
      cache_age_ms: 5220,
      prefix_changed: true,
      prefix_key: "pfx-3fe8a1d07c62",
      flags: [
        "cold_start"
      ],
      causes: [
        "model_switch"
      ]
    },
    cost: {
      usd: 0.094225,
      cache_savings_usd: 0.0,
      subscription: true
    }
  },
  "model:3:209": {
    cache: {
      data: "reported",
      reporting: "reads",
      prompt_tokens: 72930,
      hit_ratio: 0.98286,
      context_fill: 0.182325,
      model_switch: false,
      previous_key: "model:3:208",
      idle_gap_ms: 100,
      cache_age_ms: 5500,
      prefix_changed: false,
      expected_read_tokens: 72100,
      read_shortfall_tokens: 420,
      prefix_key: "pfx-3fe8a1d07c62",
      flags: [],
      causes: []
    },
    cost: {
      usd: 0.015723,
      cache_savings_usd: 0.08064,
      subscription: true
    }
  },
  "model:3:210": {
    cache: {
      data: "not_reported",
      reporting: "unreliable",
      prompt_tokens: 74900,
      context_fill: 0.285721,
      model_switch: true,
      previous_key: "model:3:209",
      idle_gap_ms: 100,
      cache_age_ms: 4600,
      flags: [
        "no_cache_data"
      ],
      causes: []
    },
    cost: {
      usd: 0.04589,
      cache_savings_usd: 0.0,
      subscription: false
    }
  },
  "model:3:211": {
    cache: {
      data: "not_reported",
      reporting: "unreliable",
      prompt_tokens: 75600,
      context_fill: 0.288391,
      model_switch: false,
      previous_key: "model:3:210",
      idle_gap_ms: 100,
      cache_age_ms: 13900,
      flags: [
        "no_cache_data"
      ],
      causes: []
    },
    cost: {
      usd: 0.046085,
      cache_savings_usd: 0.0,
      subscription: false
    }
  }
};

const demoTurnCache: Record<string, CacheRollup> = {
  "1": {
    requests: 2,
    reported_requests: 2,
    prompt_tokens: 78906,
    uncached_tokens: 6,
    cache_read_tokens: 38400,
    cache_write_tokens: 40500,
    unreported_prompt_tokens: 0,
    flag_counts: {
      cold_start: 1
    },
    cost_usd: 0.222813,
    billed_usd: 0.222813,
    cache_savings_usd: 0.10368,
    shortfall_usd: 0.0,
    unpriced_requests: 0,
    hit_ratio: 0.48665500722378524
  },
  "2": {
    requests: 1,
    reported_requests: 1,
    prompt_tokens: 41203,
    uncached_tokens: 3,
    cache_read_tokens: 0,
    cache_write_tokens: 41200,
    unreported_prompt_tokens: 0,
    flag_counts: {
      cache_lost: 1
    },
    cost_usd: 0.201309,
    billed_usd: 0.201309,
    cache_savings_usd: 0.0,
    shortfall_usd: 0.139725,
    unpriced_requests: 0,
    hit_ratio: 0.0
  },
  "3": {
    requests: 8,
    reported_requests: 6,
    prompt_tokens: 371842,
    uncached_tokens: 73362,
    cache_read_tokens: 225880,
    cache_write_tokens: 72600,
    unreported_prompt_tokens: 150500,
    flag_counts: {
      miss_after_idle: 1,
      write_spike: 1,
      cold_start: 1,
      no_cache_data: 2
    },
    cost_usd: 0.560819,
    billed_usd: 0.450871,
    cache_savings_usd: 0.49698,
    shortfall_usd: 0.148695,
    unpriced_requests: 0,
    hit_ratio: 0.6074623092603848
  }
};

const demoThreadCache: ThreadCache = {
  requests: 11,
  reported_requests: 9,
  prompt_tokens: 491951,
  uncached_tokens: 73371,
  cache_read_tokens: 264280,
  cache_write_tokens: 154300,
  unreported_prompt_tokens: 150500,
  flag_counts: {
    cold_start: 2,
    cache_lost: 1,
    miss_after_idle: 1,
    write_spike: 1,
    no_cache_data: 2
  },
  cost_usd: 0.984941,
  billed_usd: 0.874993,
  cache_savings_usd: 0.60066,
  shortfall_usd: 0.28842,
  unpriced_requests: 0,
  hit_ratio: 0.5372079739648867,
  models: [
    {
      provider: "anthropic",
      model: "claude-sonnet-4-6",
      reporting: "reads_and_writes",
      data: "reported",
      context_limit: 200000,
      subscription: false,
      ttl_secs: 300,
      median_warm_write_tokens: 2300,
      requests: 7,
      reported_requests: 7,
      prompt_tokens: 346921,
      uncached_tokens: 21,
      cache_read_tokens: 192600,
      cache_write_tokens: 154300,
      unreported_prompt_tokens: 0,
      flag_counts: {
        cold_start: 1,
        cache_lost: 1,
        miss_after_idle: 1,
        write_spike: 1
      },
      cost_usd: 0.783018,
      billed_usd: 0.783018,
      cache_savings_usd: 0.52002,
      shortfall_usd: 0.28842,
      unpriced_requests: 0,
      hit_ratio: 0.5551696207493925
    },
    {
      provider: "openai-codex",
      model: "gpt-5.1-codex",
      reporting: "reads",
      data: "reported",
      context_limit: 400000,
      subscription: true,
      median_warm_write_tokens: 0,
      requests: 2,
      reported_requests: 2,
      prompt_tokens: 145030,
      uncached_tokens: 73350,
      cache_read_tokens: 71680,
      cache_write_tokens: 0,
      unreported_prompt_tokens: 0,
      flag_counts: {
        cold_start: 1
      },
      cost_usd: 0.109948,
      billed_usd: 0.0,
      cache_savings_usd: 0.08064,
      shortfall_usd: 0.0,
      unpriced_requests: 0,
      hit_ratio: 0.49424257050265463
    },
    {
      provider: "openrouter",
      model: "moonshotai/kimi-k2",
      reporting: "unreliable",
      data: "not_reported",
      context_limit: 262144,
      subscription: false,
      requests: 2,
      reported_requests: 0,
      prompt_tokens: 0,
      uncached_tokens: 0,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      unreported_prompt_tokens: 150500,
      flag_counts: {
        no_cache_data: 2
      },
      cost_usd: 0.091975,
      billed_usd: 0.091975,
      cache_savings_usd: 0.0,
      shortfall_usd: 0.0,
      unpriced_requests: 0
    }
  ]
};

for (const turn of demoTrajectory.turns) {
  turn.cache = demoTurnCache[String(turn.index)];
  for (const span of turn.spans) Object.assign(span, demoSpanCache[span.key]);
}
demoTrajectory.cache = demoThreadCache;

/** A report a browser test put on `window.__zdxDemoTrajectory`, e.g. real `zdx threads inspect --json` output. */
export function demoTrajectoryOverride(): ThreadTrajectoryReport | undefined {
  return (window as unknown as { __zdxDemoTrajectory?: ThreadTrajectoryReport }).__zdxDemoTrajectory;
}

export const demoArtifacts: ArtifactsResponse = {
  artifacts: [
    {
      key: "1a2b3c4d5e6f7a8b",
      name: "provider-comparison.html",
      path: "/Users/me/.zdx/artifacts/threads/demo/provider-comparison.html",
      rel: "provider-comparison.html",
      mime: "text/html",
      kind: "html",
      size_bytes: 48210,
      exists: true,
      source: "both",
      message_sequences: [8],
      modified_at: "2026-09-20T17:12:05.220Z",
    },
    {
      key: "2b3c4d5e6f7a8b9c",
      name: "latency-chart.png",
      path: "/Users/me/.zdx/artifacts/threads/demo/latency-chart.png",
      rel: "latency-chart.png",
      mime: "image/png",
      kind: "image",
      size_bytes: 61234,
      exists: true,
      source: "generated",
      message_sequences: [],
      modified_at: "2026-09-20T17:11:00.000Z",
    },
    {
      key: "3c4d5e6f7a8b9c0d",
      name: "logo.svg",
      path: "/Users/me/.zdx/artifacts/threads/demo/logo.svg",
      rel: "logo.svg",
      mime: "image/svg+xml",
      kind: "image",
      size_bytes: 412,
      exists: true,
      source: "generated",
      message_sequences: [],
      modified_at: "2026-09-20T17:09:00.000Z",
    },
    {
      key: "4d5e6f7a8b9c0d1e",
      name: "voice-note.ogg",
      path: "/Users/me/.zdx/artifacts/threads/demo/voice-note.ogg",
      rel: "voice-note.ogg",
      mime: "audio/ogg",
      kind: "audio",
      size_bytes: 182400,
      exists: true,
      source: "generated",
      message_sequences: [],
      modified_at: "2026-09-20T17:10:00.000Z",
    },
    {
      key: "7a8b9c0d1e2f3a4b",
      name: "screen-recording.mp4",
      path: "/Users/me/.zdx/artifacts/threads/demo/screen-recording.mp4",
      rel: "screen-recording.mp4",
      mime: "video/mp4",
      kind: "video",
      size_bytes: 24117248,
      exists: true,
      source: "generated",
      message_sequences: [],
      modified_at: "2026-09-20T17:06:00.000Z",
    },
    {
      key: "5e6f7a8b9c0d1e2f",
      name: "release-notes.md",
      path: "/Users/me/.zdx/artifacts/threads/demo/release-notes.md",
      rel: "release-notes.md",
      mime: "text/markdown",
      kind: "markdown",
      size_bytes: 620,
      exists: true,
      source: "generated",
      message_sequences: [],
      modified_at: "2026-09-20T17:08:00.000Z",
    },
    {
      key: "6f7a8b9c0d1e2f3a",
      name: "retry.rs",
      path: "/Users/me/.zdx/artifacts/threads/demo/retry.rs",
      rel: "retry.rs",
      mime: "text/plain",
      kind: "text",
      size_bytes: 540,
      exists: true,
      source: "generated",
      message_sequences: [],
      modified_at: "2026-09-20T17:07:00.000Z",
    },
  ],
};

const DEMO_MARKDOWN = `# Release notes

Changes since **v0.4**:

- Text, Markdown, and code artifacts open in the preview.
- Long files show the first part, with a download for the rest.

| Kind | Preview |
| --- | --- |
| Markdown | rendered, with a Source view |
| Code | line numbers and syntax colours |

\`\`\`rust
fn main() { println!("hi"); }
\`\`\`

See [the docs](https://example.com/docs).
`;

const DEMO_RUST = `use std::time::Duration;

/// Retries \`op\` up to \`attempts\` times with a fixed delay.
pub fn retry<T, E>(attempts: u32, delay: Duration, mut op: impl FnMut() -> Result<T, E>) -> Result<T, E> {
    let mut last = op();
    for _ in 1..attempts {
        if last.is_ok() {
            break;
        }
        std::thread::sleep(delay);
        last = op();
    }
    last
}
`;

/**
 * A page that exercises annotation: a fixed header, an inner scroll container,
 * a transformed card, a canvas chart, a link, and a button.
 */
function demoArtifactPage(path: string): string {
  const rows = Array.from(
    { length: 12 },
    (_, i) => `<tr><td>Provider ${i + 1}</td><td>${((i * 7) % 40) + 10} ms</td><td>$${(i * 0.13 + 0.4).toFixed(2)}</td></tr>`,
  ).join("");
  return `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Demo</title>
<style>body{font-family:system-ui,sans-serif;margin:0;color:#1b1f1b}header{position:fixed;top:0;left:0;right:0;background:#183323;color:#e9f5ed;padding:10px 16px;z-index:5}
main{padding:56px 16px 16px}h1{font-size:22px}.card{border:1px solid #ccd;border-radius:8px;padding:12px;margin:12px 0}.tilt{transform:rotate(-1.5deg)}
.scroll{max-height:140px;overflow:auto}.grid{display:grid;grid-template-columns:1fr 1fr;gap:8px}.plan h3{margin:0 0 4px}.price{font-weight:600}table{width:100%;border-collapse:collapse}td{border-bottom:1px solid #eee;padding:6px}button{padding:8px 12px}</style></head>
<body><header id="top">Provider report · ünïcødé ✓</header><main><h1 id="title">Provider comparison</h1><p class="lede">Latency and cost per provider, from ${path}.</p>
<div class="card" id="summary"><h2>Summary</h2><p>Provider 3 is fastest. <a href="https://example.com/details" id="details">Details</a></p>
<button id="refresh" onclick="document.getElementById('clicked').textContent='clicked'">Refresh</button> <span id="clicked"></span></div>
<section id="plans" class="plans"><h2>Plans</h2><div class="grid"><div class="card plan"><h3>Basic</h3><p class="price">$9 per month</p><ul><li>1 project</li><li>Email support</li></ul></div><div class="card plan"><h3>Pro</h3><p class="price">$29 per month</p><ul><li>10 projects</li><li>Priority support</li></ul></div></div></section>
<div class="card tilt" id="chart-card"><h2>Chart</h2><canvas id="chart" width="320" height="120"></canvas></div>
<div class="card"><h2>Table</h2><div class="scroll" id="table-scroll"><table>${rows}</table></div></div><footer><p>Generated for the demo.</p></footer></main>
<script>const c=document.getElementById('chart').getContext('2d');[40,80,30,100,60].forEach((h,i)=>{c.fillStyle='#2f8052';c.fillRect(20+i*60,120-h,40,h)});</script></body></html>`;
}

/** Demo submit: keeps the last payload on `window` so a browser test can read it. */
export function demoSendFeedback(payload: FeedbackSubmissionPayload): ArtifactFeedbackResponse {
  const w = window as unknown as { __zdxFeedback?: FeedbackSubmissionPayload[] };
  w.__zdxFeedback = [...(w.__zdxFeedback ?? []), payload];
  return { status: "queued", annotations: payload.annotations.length, stale: payload.allow_stale };
}

/**
 * Demo share links, kept per artifact path in memory like the Worker keeps
 * them: one active link, fresh address after a revoke or an expiry. A browser
 * test can make the next call of one kind fail with
 * `window.__zdxDemoShareFail = { op: "create", status: 504, message }` (taken
 * once), slow every call with `window.__zdxDemoShareDelayMs`, or start a
 * path in a given state with `window.__zdxDemoShareSeed = { [path]: status }`.
 */
const demoShares = new Map<string, ShareStatus>();
const DEMO_SHARE_SPAN: Record<ShareExpiry, number | null> = {
  "24h": 86_400_000,
  "7d": 7 * 86_400_000,
  "30d": 30 * 86_400_000,
  never: null,
};

export async function demoShare(
  op: "status" | "create" | "update" | "expiry" | "revoke",
  path: string,
  req?: { expires?: ShareExpiry; sha256?: string; url?: string; replaces?: string },
): Promise<ShareStatus> {
  const w = window as unknown as {
    __zdxDemoShareFail?: { op: string; status: number; message: string };
    __zdxDemoShareDelayMs?: number;
    __zdxDemoShareCalls?: string[];
    __zdxDemoShareSeed?: Record<string, ShareStatus>;
  };
  w.__zdxDemoShareCalls = [...(w.__zdxDemoShareCalls ?? []), op];
  const seed = w.__zdxDemoShareSeed?.[path];
  if (seed) {
    demoShares.set(path, seed);
    delete w.__zdxDemoShareSeed![path];
  }
  await new Promise((resolve) => setTimeout(resolve, w.__zdxDemoShareDelayMs ?? 250));
  const fail = w.__zdxDemoShareFail;
  if (fail && fail.op === op) {
    w.__zdxDemoShareFail = undefined;
    const { ApiError } = await import("./api");
    throw new ApiError(fail.message, fail.status);
  }
  const now = Date.now();
  let current = demoShares.get(path) ?? { share: null, ended: null };
  if (current.share?.expires_at && Date.parse(current.share.expires_at) <= now) {
    current = { share: null, ended: { reason: "expired", at: current.share.expires_at } };
  }
  const iso = (ms: number) => new Date(ms).toISOString();
  const expiry = (value: ShareExpiry) => (DEMO_SHARE_SPAN[value] === null ? null : iso(now + DEMO_SHARE_SPAN[value]!));
  const { ApiError } = await import("./api");
  switch (op) {
    case "create": {
      if (current.share) throw new ApiError("This file already has an active link.", 409);
      const bytes = crypto.getRandomValues(new Uint8Array(32));
      const token = btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
      const blob = await demoArtifactBlob(path);
      current = {
        share: {
          url: `https://share.zdx.dev/s/${token}`,
          created_at: iso(now),
          expires_at: expiry(req!.expires!),
          sha256: req!.sha256!,
          size_bytes: blob.size,
          updated_at: null,
        },
        ended: null,
      };
      break;
    }
    case "update": {
      if (!current.share) throw new ApiError("This link is no longer active.", 409);
      if (current.share.url !== req!.url) throw new ApiError("This link was replaced by a newer one.", 409);
      if (current.share.sha256 === req!.sha256) break;
      if (current.share.sha256 !== req!.replaces) {
        throw new ApiError("The link now shows another version, maybe updated from another device. Nothing was changed.", 409);
      }
      const blob = await demoArtifactBlob(path);
      const onDisk = Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", await blob.arrayBuffer())))
        .map((byte) => byte.toString(16).padStart(2, "0"))
        .join("");
      if (onDisk !== req!.sha256) {
        throw new ApiError("The file changed again after the version on screen. Update the preview, check the new version, then update the shared version.", 412);
      }
      current = { share: { ...current.share, sha256: onDisk, size_bytes: blob.size, updated_at: iso(now) }, ended: null };
      break;
    }
    case "expiry":
      if (!current.share) throw new ApiError("This link is no longer active.", 409);
      if (current.share.url !== req!.url) throw new ApiError("This link was replaced by a newer one.", 409);
      current = { share: { ...current.share, expires_at: expiry(req!.expires!) }, ended: null };
      break;
    case "revoke":
      if (current.share && current.share.url !== req!.url) throw new ApiError("This link was replaced by a newer one.", 409);
      if (current.share) current = { share: null, ended: { reason: "revoked", at: iso(now) } };
      break;
  }
  demoShares.set(path, current);
  return structuredClone(current);
}

let demoChart: Promise<Blob> | null = null;

/**
 * A landscape PNG chart, so a portrait phone shows it letterboxed. Encoded
 * once: the same bytes every time, like a file on disk.
 */
function demoChartPng(): Promise<Blob> {
  demoChart ??= drawDemoChart();
  return demoChart;
}

async function drawDemoChart(): Promise<Blob> {
  const canvas = document.createElement("canvas");
  canvas.width = 1200;
  canvas.height = 800;
  const ctx = canvas.getContext("2d")!;
  ctx.fillStyle = "#ffffff";
  ctx.fillRect(0, 0, 1200, 800);
  ctx.fillStyle = "#1b1f1b";
  ctx.font = "600 44px system-ui, sans-serif";
  ctx.fillText("Latency by provider (ms)", 60, 90);
  [220, 480, 160, 600, 340, 420].forEach((h, i) => {
    ctx.fillStyle = i === 3 ? "#c0392b" : "#2f8052";
    ctx.fillRect(100 + i * 170, 720 - h, 110, h);
    ctx.fillStyle = "#4b504a";
    ctx.font = "28px system-ui, sans-serif";
    ctx.fillText(`P${i + 1}`, 130 + i * 170, 765);
  });
  ctx.strokeStyle = "#8a8f89";
  ctx.lineWidth = 3;
  ctx.strokeRect(2, 2, 1196, 796);
  return await new Promise<Blob>((resolve) => canvas.toBlob((blob) => resolve(blob!), "image/png"));
}

type DemoOverride = Blob | Omit<ArtifactImageCopy, "blob"> & { blob: Blob } | { error: string; original: Blob };

function demoOverride(path: string): DemoOverride | undefined {
  return (window as unknown as { __zdxDemoArtifacts?: Record<string, DemoOverride> }).__zdxDemoArtifacts?.[path];
}

async function sha256Of(blob: Blob): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", await blob.arrayBuffer());
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

/**
 * Stands in for `GET /artifacts/image`. The demo chart is already a small
 * upright PNG, so it is its own canonical copy. A browser test serves a copy
 * the engine made through `window.__zdxDemoArtifacts[path]` (`{ blob,
 * sourceSha256, canonicalSha256, width, height, sourceWidth, sourceHeight }`), or a refusal
 * (`{ error, original }`). Other images (the SVG) are refused like the server.
 */
export async function demoArtifactImage(path: string): Promise<ArtifactImageCopy | { error: string }> {
  const override = demoOverride(path);
  if (override && "error" in override) return { error: override.error };
  if (override && "canonicalSha256" in override) return override;
  if (!path.endsWith(".png")) return { error: "Annotation works on PNG, JPEG, and WebP images, not SVG files." };
  const blob = await demoChartPng();
  const sha = await sha256Of(blob);
  return { blob, sourceSha256: sha, canonicalSha256: sha, width: 1200, height: 800, sourceWidth: 1200, sourceHeight: 800 };
}

/** Stands in for `GET /artifacts/version`: the hash of what the demo would
 *  serve for `path` now (an image override names its source hash). */
export async function demoArtifactVersion(path: string): Promise<ArtifactVersion> {
  const override = demoOverride(path);
  if (override && "sourceSha256" in override) {
    return { sha256: override.sourceSha256, size_bytes: override.blob.size, modified_at: null };
  }
  const blob = await demoArtifactBlob(path);
  return { sha256: await sha256Of(blob), size_bytes: blob.size, modified_at: null };
}

/**
 * Demo bytes for artifact previews: a page, a PNG chart, a passive SVG,
 * Markdown and Rust text, silence audio, and stand-in video bytes. A browser
 * test can serve other bytes for a path through `window.__zdxDemoArtifacts`.
 */
export async function demoArtifactBlob(path: string): Promise<Blob> {
  const override = demoOverride(path);
  if (override instanceof Blob) return override;
  if (override && "original" in override) return override.original;
  if (path.endsWith(".html")) {
    return new Blob([demoArtifactPage(path)], { type: "text/html" });
  }
  if (path.endsWith(".png")) return await demoChartPng();
  if (path.endsWith(".md")) return new Blob([DEMO_MARKDOWN], { type: "text/markdown" });
  if (path.endsWith(".rs")) return new Blob([DEMO_RUST], { type: "text/plain" });
  // Demo video bytes are a stand-in, not a playable file: a browser test
  // serves real bytes for a path through `window.__zdxDemoArtifacts`.
  if (path.endsWith(".mp4")) return new Blob(["demo-video"], { type: "video/mp4" });
  if (/\.(png|jpg|jpeg|gif|webp|svg)$/.test(path)) {
    return new Blob(
      [
        `<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><rect width="400" height="200" fill="#183323"/><text x="20" y="110" fill="#e9f5ed" font-size="24">Demo image</text></svg>`,
      ],
      { type: "image/svg+xml" },
    );
  }
  return new Blob(["demo"], { type: "text/plain" });
}

export const demoGit: GitResponse = {
  repository: {
    name: "zdx",
    root: "/Users/me/projects/personal/zdx",
    source: "bot_root",
    thread_id: null,
    branch: "master",
    head: "a1b2c3d4",
    upstream: "origin/master",
    ahead: 2,
    behind: 0,
    detached: false,
    clean: false,
  },
  worktrees: [],
  files: {
    staged: [{ path: "apps/web/src/app.css", status: "A" }],
    unstaged: [{ path: "crates/zdx-bot/src/server.rs", status: "M" }],
    untracked: [{ path: "apps/web/src/lib/diff.ts", status: "?" }],
  },
  commits: [
    {
      hash: "a1b2c3d4e5f6",
      short_hash: "a1b2c3d",
      author: "Talles Borges",
      authored_at: "2026-08-31",
      relative_time: "2 hours ago",
      refs: "HEAD -> master",
      subject: "Scaffold Svelte Mini App with the new theme",
    },
  ],
};

export const demoDiff: GitDiffResponse = {
  path: "crates/zdx-bot/src/server.rs",
  kind: "unstaged",
  content: `diff --git a/crates/zdx-bot/src/server.rs b/crates/zdx-bot/src/server.rs
index 3f8a1c2..9d4e7b1 100644
--- a/crates/zdx-bot/src/server.rs
+++ b/crates/zdx-bot/src/server.rs
@@ -31,9 +31,11 @@ use crate::telegram::Client;
 
-const APP_HTML: &str = include_str!("app.html");
+#[derive(RustEmbed)]
+#[folder = "../../apps/web/dist"]
+struct Assets;
 
 pub(crate) fn create_router(state: Arc<ServerState>) -> Router {
     let api = Router::new()
         .route("/threads/{id}", get(thread_handler))
-        .route("/monitor", get(monitor_handler));
+        .route("/monitor", get(monitor_handler))
+        .route("/activity", get(activity_handler));
 
     Router::new().nest("/api", api)
 }
@@ -88,7 +90,7 @@ async fn thread_handler(
     // Cache the snapshot so the hot path never rebuilds it.
-    let ttl = Duration::from_secs(30);
+    let ttl = Duration::from_secs(15);
     let mut cache = state.monitor_cache.lock().await;
     if let Some(hit) = cache.get("monitor") {
         return Ok(Json(hit.clone()));`,
  bytes: 981,
  lines: 30,
  truncated: false,
  limit_bytes: 262144,
};

export const demoMonitor: MonitorResponse = {
  generated_at: new Date().toISOString(),
  services: [
    { name: "bot", running: true, installed: true, pid: 4821, uptime: "3d 4h" },
    { name: "scheduler", running: true, installed: true, pid: 4822, uptime: "3d 4h" },
    { name: "indexer", running: false, installed: true, pid: null, uptime: null },
  ],
  active_agents: [
    {
      pid: 91234,
      thread_id: "telegram--1001234567890-topic-18012",
      parent_thread_id: null,
      surface: "telegram",
      role: "main",
      model: "claude-sonnet-4-6",
      provider: "anthropic",
      account: "max",
      thinking: "medium",
      uptime: "2m 14s",
      run: {
        state: "tool",
        label: "bash: just ci-fast",
        started_at: "2026-09-20T17:14:00.000Z",
        turn_elapsed_secs: 134,
        seconds_since_activity: 1,
        seconds_since_heartbeat: 3,
        running_tools: 1,
        finished_tools: 0,
      },
    },
  ],
  background_processes: [],
  jobs: [
    {
      name: "daily-review",
      schedule: { kind: "recurring", cron: "0 9 * * *" },
      status: "scheduled",
      next_run_at: "2026-09-21T12:00:00Z",
      last_run: {
        run_id: "demo-run-1",
        trigger: "scheduler",
        outcome: "succeeded",
        scheduled_for: "2026-09-20T12:00:00Z",
        finished_at: "2026-09-20T12:04:10Z",
        error: null,
        thread_id: "job-daily-review-20260920-120000",
      },
      error: null,
    },
    {
      name: "renew-domain",
      schedule: { kind: "once", run_at: "2026-09-22T09:00:00-03:00" },
      status: "pending",
      next_run_at: "2026-09-22T12:00:00Z",
      last_run: null,
      error: null,
    },
    {
      name: "weekly-digest",
      schedule: { kind: "recurring", cron: "0 8 * * 1" },
      status: "scheduled",
      next_run_at: "2026-09-21T11:00:00Z",
      last_run: {
        run_id: "demo-run-2",
        trigger: "scheduler",
        outcome: "failed",
        scheduled_for: "2026-09-14T11:00:00Z",
        finished_at: "2026-09-14T11:00:03Z",
        error: "execute prompt: HTTP 401: Invalid API Key",
        thread_id: "job-weekly-digest-20260914-110000",
      },
      error: null,
    },
    { name: "inbox-triage", schedule: { kind: "manual" }, status: "manual", next_run_at: null, last_run: null, error: null },
    {
      name: "broken",
      schedule: null,
      status: "invalid",
      next_run_at: null,
      last_run: null,
      error: "unknown field `schedul`, expected one of `schedule`, `run_at`, `grace_secs`, ...",
    },
  ],
  jobs_error: null,
  config: {
    model: "claude-sonnet-4-6",
    model_mode: "mode:smart",
    thinking: "medium",
    max_tokens: 64000,
    subagents_enabled: true,
    mode_count: 3,
    helper_models: [{ role: "title", model: "claude-haiku-5-5" }],
    server_enabled: true,
    server_port: 4141,
  },
  config_error: null,
  subscriptions: (() => {
    const at = (ms: number) => new Date(Date.now() + ms).toISOString();
    const h = 3_600_000;
    const win = (label: string, used_percent: number, reset: number | null, scope: string | null) => ({
      label,
      used_percent,
      resets_at: reset === null ? null : at(reset),
      scope,
    });
    // Same shape as live quotas: two `weekly` windows on different scopes, a
    // window without a reset time, a long label, and an account error.
    return [
      {
        provider: "claude-cli",
        name: "Claude",
        plan: "claude_max_20x",
        error: null,
        windows: [win("5h", 34, 2.2 * h, null), win("weekly", 78, 52 * h, null), win("weekly", 12, 52 * h, "Fable")],
      },
      {
        provider: "claude-cli",
        name: "Claude @work",
        plan: "claude_max_5x",
        error: null,
        windows: [win("5h", 0, null, null), win("weekly", 93, 62 * h, null)],
      },
      {
        provider: "google-antigravity",
        name: "Antigravity",
        plan: null,
        error: null,
        windows: [win("weekly", 3.4, 114 * h, "Gemini Models"), win("weekly", 0, 167 * h, "Gemini 4 Argon")],
      },
      {
        provider: "github-copilot",
        name: "Copilot",
        plan: "individual",
        error: null,
        windows: [win("premium", 3.7, 176 * h, "56 of 1500")],
      },
      { provider: "grok-build", name: "Grok", plan: null, error: "expired · re-login in zdx", windows: [] },
    ];
  })(),
  subscriptions_status: "ready",
  subscriptions_age: "12s",
};

const src = (layer: "default" | "global" | "workspace" | "ancestor", label: string) => ({
  layer,
  path: layer === "default" ? null : `/home/user/${label}/.zdx/config.toml`,
  label,
});

function demoSetting(
  key: string,
  group: string,
  label: string,
  value: string | null,
  source: ReturnType<typeof src>,
  inherited: [string | null, ReturnType<typeof src>] = [value, source],
): WorkspaceSetting {
  return {
    key,
    group,
    label,
    kind: "chat",
    value,
    resolves_to: null,
    source,
    inherited_value: inherited[0],
    inherited_source: inherited[1],
  };
}

export const demoWorkspaces: WorkspacesResponse = {
  workspaces: [
    {
      root: "/home/user/projects/example-app",
      name: "example-app",
      profiles: ["example-app"],
      current: true,
      overlay_path: "/home/user/projects/example-app/.zdx/config.toml",
      has_overlay: true,
      overlay_is_global: false,
      error: null,
      settings: [
        demoSetting("model", "core", "model", "anthropic:claude-opus@high", src("workspace", "example-app"), [
          "anthropic:claude-sonnet@medium",
          src("ancestor", "projects"),
        ]),
        demoSetting("title_model", "helper models", "title_model", "gemini:flash-lite", src("global", "global")),
        demoSetting("tldr_model", "helper models", "tldr_model", "gemini:flash-lite", src("default", "default")),
        demoSetting(
          "subagents.overrides.orchestrator.model",
          "subagents",
          "orchestrator",
          "openai:gpt-5@high",
          src("global", "global"),
        ),
        demoSetting("subagents.overrides.explorer.model", "subagents", "explorer", null, src("default", "default")),
      ],
    },
    {
      root: "/home/user/projects/other",
      name: "other",
      profiles: ["other", "other-orchestrator"],
      current: false,
      overlay_path: "/home/user/projects/other/.zdx/config.toml",
      has_overlay: false,
      overlay_is_global: false,
      error: null,
      settings: [
        demoSetting("model", "core", "model", "anthropic:claude-sonnet@medium", src("ancestor", "projects")),
      ],
    },
  ],
};

/** Provider shares of one demo day, sorted by provider id like the server. */
function demoProviderShares(i: number): [string, number][] {
  const codex = 0.15 + 0.1 * Math.abs(Math.cos(i));
  const gemini = i % 2 === 0 ? 0.06 : 0;
  return [
    ["claude-cli", 1 - codex - gemini] as [string, number],
    ["gemini", gemini] as [string, number],
    ["openai-codex", codex] as [string, number],
  ].filter(([, part]) => part > 0);
}

/** Usage fixture: the window scales the same shape so 7d and 30d differ. */
function demoUsageTotals(days: number): DemoUsageTotals {
  const k = days / 7;
  const counts = (tokens: number, threads: number, requests: number) => ({
    threads: Math.round(threads * k),
    requests: Math.round(requests * k),
    tokens: Math.round(tokens * k),
    input: Math.round(tokens * k * 0.02),
    output: Math.round(tokens * k * 0.01),
    cache_read: Math.round(tokens * k * 0.92),
    cache_write: Math.round(tokens * k * 0.05),
  });
  const by_project: ProjectUsage[] = [
    { project: "/Users/demo/projects/work/acme/signing-host", ...counts(2_250_000_000, 170, 14126) },
    { project: "/Users/demo/projects/work/acme/os", ...counts(1_610_000_000, 97, 8902) },
    { project: "/Users/demo/Documents", ...counts(936_000_000, 356, 6219) },
    { project: "/Users/demo/projects/work/acme", ...counts(710_000_000, 101, 4834) },
    { project: "/Users/demo/projects/personal/zdx", ...counts(378_000_000, 70, 3029) },
    { project: "/Users/demo/.zdx/artifacts/threads/bde5d119/prompt-review", ...counts(9_600_000, 3, 63) },
    { project: "/Users/demo/projects/personal/notes-app", ...counts(2_800_000, 1, 78) },
    { project: null, ...counts(62_000, 2, 3) },
  ];
  const by_run: Omit<RunUsage, "prompt_tokens" | "peak">[] = [
    { kind: "worker", name: null, ...counts(5_300_000_000, 136, 33498) },
    { kind: "profile", name: "orchestrator", ...counts(697_000_000, 48, 4058) },
    { kind: "subagent", name: "html-artifact-specialist", ...counts(189_000_000, 54, 2670) },
    { kind: "helper", name: "read_thread", ...counts(113_000_000, 437, 437) },
    { kind: "agent", name: null, ...counts(19_800_000, 73, 510) },
    { kind: "subagent", name: "explorer", ...counts(18_800_000, 48, 500) },
    { kind: "subagent", name: "oracle", ...counts(10_900_000, 15, 153) },
    { kind: "helper", name: "handoff", ...counts(3_800_000, 18, 36) },
    { kind: "helper", name: "title", ...counts(10_900, 47, 47) },
  ];
  const total = by_run.reduce(
    (acc, r) => ({
      tokens: acc.tokens + r.tokens,
      requests: acc.requests + r.requests,
      input: acc.input + r.input,
      output: acc.output + r.output,
      cache_read: acc.cache_read + r.cache_read,
      cache_write: acc.cache_write + r.cache_write,
    }),
    { tokens: 0, requests: 0, input: 0, output: 0, cache_read: 0, cache_write: 0 },
  );
  const today = Math.floor(Date.now() / 86_400_000);
  return {
    days,
    ...total,
    billed_usd: 0.58,
    subscription_tokens: total.tokens,
    unknown_pricing_rows: 0,
    threads_scanned: 14_800,
    by_provider: [],
    by_model: [],
    daily: Array.from({ length: days }, (_, i) => {
      const day = today - days + 1 + i;
      // One idle day per week shows how the chart draws a gap.
      if (i % 7 === 3) return { day, requests: 0, tokens: 0, uncached_tokens: 0, fresh_input_tokens: 0, output_tokens: 0, by_provider: [] };
      const tokens = Math.round((total.tokens / days) * (0.6 + 0.8 * Math.abs(Math.sin(i * 1.7))));
      const by_provider = demoProviderShares(i).map(([provider, part]) => ({
        provider,
        requests: Math.round((tokens * part) / 180_000),
        tokens: Math.round(tokens * part),
        uncached_tokens: Math.round(tokens * part * 0.08),
        fresh_input_tokens: Math.round(tokens * part * 0.06),
        output_tokens: Math.round(tokens * part * 0.02),
      }));
      return {
        day,
        requests: by_provider.reduce((sum, p) => sum + p.requests, 0),
        tokens: by_provider.reduce((sum, p) => sum + p.tokens, 0),
        uncached_tokens: by_provider.reduce((sum, p) => sum + p.uncached_tokens, 0),
        fresh_input_tokens: by_provider.reduce((sum, p) => sum + p.fresh_input_tokens, 0),
        output_tokens: by_provider.reduce((sum, p) => sum + p.output_tokens, 0),
        by_provider,
      };
    }),
    previous: {
      requests: Math.round(total.requests * 1.3),
      tokens: Math.round(total.tokens * 1.3),
      uncached_tokens: Math.round(total.tokens * 1.3 * 0.08),
      fresh_input_tokens: Math.round(total.tokens * 1.3 * 0.06),
      output_tokens: Math.round(total.tokens * 1.3 * 0.02),
    },
    by_project,
    by_run,
    unindexed_threads: 0,
    config_error: null,
  };
}

/** A pending secret request for the form (`?view=secret&id=…&demo=1`). The
 *  key is a fixed test key; a browser test reads the sealed answer from
 *  `window.__zdxSecretAnswers`. */
export function demoSecret(id: string): SecretDescriptor {
  const now = Math.floor(Date.now() / 1000);
  return {
    id,
    thread_id: "worker-example",
    origin: "https://login.example.com",
    url: "https://login.example.com/session",
    title: "Sign in to Example",
    fields: [
      { id: "f1", kind: "password", label: "Password", input_type: "password", frame_origin: "https://login.example.com" },
      { id: "f2", kind: "card-cvv", label: "Security code", input_type: "text", frame_origin: "https://pay.example.net" },
    ],
    note: "Sign in to download the March invoice.",
    public_key: "BK1wvOz6ZTIaVM-VtR4QVDO6oTRaqptdTW89SQfdf44tFMvviVfMWnzmeK4Y12DhWMNxVeRVzUBALJ-sDJ8u1o8",
    created_at: now,
    expires_at: now + 300,
  };
}

export function demoAnswerSecret(answer: { sealed: SealedSecret } | { deny: true }): { status: "answered" | "denied" } {
  const w = window as unknown as { __zdxSecretAnswers?: unknown[] };
  w.__zdxSecretAnswers = [...(w.__zdxSecretAnswers ?? []), answer];
  return { status: "deny" in answer ? "denied" : "answered" };
}

type DemoRun = Omit<RunUsage, "prompt_tokens" | "peak">;
type DemoUsageTotals = Omit<UsageResponse, "by_run" | "by_run_daily"> & { by_run: DemoRun[] };

/** Synthetic largest prompts per run kind (7-day window; 30 days is larger).
 *  `stale` answers "Request not found", as a locator that no longer matches. */
const DEMO_PEAKS: Record<string, { scenario: string; prompt: number; line: number }> = {
  "worker:": { scenario: "worker", prompt: 162_410, line: 206 },
  "profile:orchestrator": { scenario: "orchestrator", prompt: 141_050, line: 23 },
  "subagent:html-artifact-specialist": { scenario: "legacy", prompt: 96_300, line: 8 },
  "helper:read_thread": { scenario: "reader", prompt: 74_020, line: 3 },
  "agent:": { scenario: "direct", prompt: 58_900, line: 204 },
  "subagent:explorer": { scenario: "explorer", prompt: 118_300, line: 23 },
  "subagent:oracle": { scenario: "gone", prompt: 88_000, line: 10 },
  "helper:handoff": { scenario: "stale", prompt: 31_500, line: 3 },
  "helper:title": { scenario: "title", prompt: 880, line: 3 },
};

function demoPeak(run: DemoRun, days: number, day: number | null, scale = 1): RunUsage["peak"] {
  const peak = DEMO_PEAKS[`${run.kind}:${run.name ?? ""}`];
  if (!peak) return null;
  const grow = days > 7 ? 1.06 : 1;
  return {
    prompt_tokens: Math.round(peak.prompt * grow * scale),
    thread_id: `demo-${peak.scenario}${day === null ? "" : `-d${day}`}`,
    line: peak.line,
    day,
  };
}

/** Usage fixture with each run kind's prompt input, largest prompt, and a
 *  per-day split. A browser test can replace a window's report with real
 *  engine output through `window.__zdxDemoUsage = { [days]: report }`. */
export function demoUsage(days: number): UsageResponse {
  const injected = (window as unknown as { __zdxDemoUsage?: Record<number, UsageResponse> }).__zdxDemoUsage?.[days];
  if (injected) return injected;
  const base = demoUsageTotals(days);
  const prompt = (r: Pick<DemoRun, "input" | "cache_read" | "cache_write">) => r.input + r.cache_read + r.cache_write;
  const active = base.daily.filter((d) => d.tokens > 0);
  const total = active.reduce((sum, d) => sum + d.tokens, 0) || 1;
  // Each run's window peak sits on the window's busiest day.
  const busiest = active.reduce((best, d) => (d.tokens > best.tokens ? d : best), active[0]);
  const by_run: RunUsage[] = base.by_run.map((run) => ({
    ...run,
    prompt_tokens: prompt(run),
    peak: demoPeak(run, days, busiest?.day ?? null),
  }));
  const by_run_daily = active.map((d) => {
    const share = d.tokens / total;
    const peakScale = d.day === busiest?.day ? 1 : 0.45 + 0.5 * share * active.length * 0.5;
    return {
      day: d.day,
      by_run: base.by_run
        .map((run, i) => {
          // Helpers skip some days, so a day can miss a run kind.
          if (run.kind === "helper" && (d.day + i) % 3 === 0) return null;
          const part = (n: number) => Math.round(n * share);
          const counts = {
            threads: Math.max(1, Math.round(run.threads * share * 2)),
            requests: part(run.requests),
            tokens: part(run.tokens),
            input: part(run.input),
            output: part(run.output),
            cache_read: part(run.cache_read),
            cache_write: part(run.cache_write),
          };
          const peak = demoPeak(run, days, d.day, Math.min(1, peakScale));
          return { kind: run.kind, name: run.name, ...counts, prompt_tokens: prompt(counts), peak };
        })
        .filter((run): run is RunUsage => run !== null),
    };
  });
  return { ...base, by_run, by_run_daily };
}

const DEMO_PARTS: Record<string, UsageRequestDetail["prompt_bytes"]> = {
  worker: { system: 61_200, tools: 45_300, runtime: 9_100, messages: 218_400, tool_results: 262_800, reasoning: 14_200 },
  orchestrator: { system: 58_900, tools: 31_700, runtime: 8_800, messages: 380_200, tool_results: 50_400 },
  reader: { helper_rules: 7_240, helper_goal: 912, helper_transcript: 268_100 },
  direct: { system: 61_200, tools: 45_300, runtime: 9_100, messages: 96_500, tool_results: 18_000, images: 2 },
  explorer: { system: 34_100, tools: 24_200, runtime: 6_300, messages: 98_400, tool_results: 288_000 },
  title: { helper_rules: 1_910, helper_goal: 1_420 },
};

/** A request detail for a demo peak (`thread_id` `demo-<scenario>[-d<day>]`).
 *  A browser test can answer with real engine output through
 *  `window.__zdxDemoUsageRequests = { "<thread>:<line>": detail }`, and can
 *  slow the answer with `window.__zdxDemoUsageDelay` (ms). */
export async function demoUsageRequest(peak: PromptPeak): Promise<UsageRequestDetail> {
  const w = window as unknown as {
    __zdxDemoUsageRequests?: Record<string, UsageRequestDetail>;
    __zdxDemoUsageDelay?: number;
  };
  await new Promise((resolve) => setTimeout(resolve, w.__zdxDemoUsageDelay ?? 250));
  const injected = w.__zdxDemoUsageRequests?.[`${peak.thread_id}:${peak.line}`];
  if (injected) return injected;
  const threadId = peak.thread_id;
  const scenario = threadId.replace(/^demo-/, "").replace(/-d\d+$/, "");
  const { ApiError } = await import("./api");
  if (scenario === "gone") throw new ApiError("Thread not found", 404);
  if (scenario === "stale") throw new ApiError("Request not found", 404);
  const p = peak.prompt_tokens;
  const sequence = peak.line - 1;
  const split = (read: number, write: number) => ({
    cache_read_tokens: Math.round(p * read),
    cache_write_tokens: Math.round(p * write),
    input_tokens: p - Math.round(p * read) - Math.round(p * write),
  });
  const bytes = DEMO_PARTS[scenario];
  const grown = (by: Partial<Record<keyof NonNullable<typeof bytes>, number>>) =>
    bytes ? Object.fromEntries(Object.entries(bytes).map(([k, v]) => [k, Math.max(0, v - (by[k as keyof typeof by] ?? 0))])) : undefined;
  // Requests on other days are earlier in their thread, so they read
  // differently from the window's busiest day.
  const turn = 3 + ((peak.day ?? 0) % 4);
  const base = {
    thread_id: threadId,
    line: peak.line,
    day: peak.day,
    sequence,
    span_key: `model:${turn}:${sequence}`,
    turn,
    label: `Request ${turn + 1}`,
    model: "claude-sonnet-5",
    provider: "anthropic",
    started_at: peak.day === null ? null : new Date(peak.day * 86_400_000 + 15 * 3_600_000).toISOString(),
    prompt_tokens: p,
    output_tokens: 1_840,
    cache_data: "reported" as const,
    prompt_bytes: bytes,
  };
  switch (scenario) {
    case "worker":
      return {
        ...base,
        ...split(0.917, 0.057),
        context_fill: p / 200_000,
        previous: {
          sequence: sequence - 2,
          span_key: `model:3:${sequence - 2}`,
          prompt_tokens: p - 38_200,
          change_tokens: 38_200,
          model_switch: false,
          prefix_changed: false,
          prompt_bytes: grown({ tool_results: 148_000, messages: 4_100, reasoning: 3_000 }),
        },
      };
    case "orchestrator":
      return {
        ...base,
        ...split(0.934, 0.043),
        context_fill: p / 200_000,
        previous: {
          sequence: 7,
          span_key: "model:1:7",
          prompt_tokens: p - 4_900,
          change_tokens: 4_900,
          model_switch: false,
          prefix_changed: true,
          prompt_bytes: grown({ messages: 17_600, system: 1_100 }),
        },
      };
    case "legacy":
      return {
        ...base,
        ...split(0.88, 0.07),
        prompt_bytes: undefined,
        context_fill: p / 200_000,
        previous: { sequence: 2, span_key: "model:1:2", prompt_tokens: p - 12_000, change_tokens: 12_000, model_switch: false },
      };
    case "reader":
      return { ...base, ...split(0, 0), provider: "gemini", model: "gemini-3.5-flash-lite", context_fill: p / 1_000_000, label: "Request 1", turn: 1 };
    case "explorer":
      return {
        ...base,
        provider: "gemini",
        model: "gemini-3.5-pro",
        input_tokens: p,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_data: "not_reported",
        read_unknown: "omitted",
        previous: { sequence: sequence - 4, span_key: "model:3:4", prompt_tokens: p - 21_700, change_tokens: 21_700, model_switch: false },
      };
    case "direct":
      return {
        ...base,
        ...split(0.61, 0.32),
        context_fill: p / 200_000,
        previous: { sequence: 201, span_key: "model:3:201", prompt_tokens: p + 3_100, change_tokens: -3_100, model_switch: true },
      };
    default:
      return { ...base, ...split(0, 0), label: "Request 1", turn: 1 };
  }
}
