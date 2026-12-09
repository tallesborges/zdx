/**
 * Splits a user message for display. ZDX starts every prompt an orchestrator
 * sends to a worker with `[Sent by the orchestrator in thread <id>]`
 * (`frame_worker_prompt`), so the sender is reliable. The `User message:` and
 * `Orchestrator instructions:` sections are only the orchestrator prompt's
 * convention: they are parsed only after that line, and `labeled` says
 * whether the body came from the label. Older prompts named them
 * `User request:` and `Orchestrator notes:`; those are read the same way. No `$lib` imports,
 * so `sent-message.test.mjs` can load it under `bun test`.
 */
export interface SentMessage {
  /** Orchestrator thread id, when ZDX framed the message as a worker prompt. */
  sender?: string;
  /** The `User message:` (or older `User request:`) section, else the whole message without the sender line. */
  body: string;
  /** True when `body` is the orchestrator's `User message:` section. */
  labeled: boolean;
  /** The `Orchestrator instructions:` (or older `Orchestrator notes:`) section, when present and not empty. */
  instructions?: string;
}

const SENDER = /^\[Sent by the orchestrator in thread ([^\]\n]+)\][ \t]*(?:\r?\n|$)/;
const USER_MESSAGE = /^User (?:message|request):[ \t]*/;
const INSTRUCTIONS = /^Orchestrator (?:instructions|notes):[ \t]*/m;

export function parseSentMessage(text: string): SentMessage {
  const framed = SENDER.exec(text);
  if (!framed) return { body: text.trim(), labeled: false };

  const sender = framed[1].trim();
  const rest = text.slice(framed[0].length).trim();
  let body = rest;
  let instructions: string | undefined;

  const instructionsAt = INSTRUCTIONS.exec(body);
  if (instructionsAt) {
    instructions = body.slice(instructionsAt.index + instructionsAt[0].length).trim() || undefined;
    body = body.slice(0, instructionsAt.index).trim();
  }
  const userMessage = USER_MESSAGE.exec(body);
  if (userMessage) body = body.slice(userMessage[0].length).trim();

  if (!body) return { sender, body: rest, labeled: false };
  return { sender, body, labeled: userMessage !== null, instructions };
}
