import { createHash } from "node:crypto";
import type { CompletionRequest } from "../src/backend";
import type { ResolveRequest, ResolvedInput } from "../src/explorer";
import type { ExperimentInput, ExperimentService } from "../src/runner";

// Where a fake setup goes: `provider[@account]:model` at one loopback
// address per provider. The real route is covered by the Rust
// integration test and tests/installed.ts.
export function fakeRoute(spec: string) {
  const [prefix, model] = spec.includes(":") ? spec.split(":", 2) : ["", spec];
  const [provider, account] = prefix.split("@", 2);
  const destination = `http://127.0.0.1:${4000 + provider.length}`;
  return {
    route: { model: spec, provider, account: account ?? null, destination, destination_id: createHash("sha256").update(destination).digest("hex").slice(0, 16) },
    provider,
    model,
  };
}

// Stands in for `zdx exec --eval-resolve`: what a setup would send, with a
// digest over all of it. The real one is covered by tests/installed.ts and
// the Rust integration test.
export async function fakeResolve(req: ResolveRequest): Promise<ResolvedInput> {
  const { route, provider, model } = fakeRoute(req.model);
  const names = req.exec ? req.exec.tools : ["read", "grep", "bash"];
  const body = {
    model,
    provider,
    route,
    thinking: req.thinking ?? "medium",
    system: req.exec ? req.exec.system : `Synthetic ${req.role ?? "explorer"} role prompt`,
    tools: names.map((name) => ({ name, description: `${name} tool`, input_schema: { type: "object" } })),
    messages: [{ role: "user", content: req.prompt }],
  };
  return { ...body, digest: createHash("sha256").update(JSON.stringify(body)).digest("hex"), added_by_route: [] };
}

// The same for a judge call: no system prompt, no tools.
export async function fakeCompletionResolve(req: Omit<CompletionRequest, "signal" | "expect">): Promise<ResolvedInput> {
  return fakeResolve({ model: req.model, thinking: req.thinking, prompt: req.prompt, root: req.runDir, runDir: req.runDir, exec: { system: null, tools: [], stop: false } });
}

// Every launch carries the hash of the reviewed payload.
export async function launch(service: ExperimentService, input: ExperimentInput) {
  const { payload_hash } = await service.preview(input);
  return service.create({ ...input, payload_hash });
}
