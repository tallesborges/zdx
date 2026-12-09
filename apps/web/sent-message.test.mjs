import { expect, test } from "bun:test";
import { parseSentMessage } from "./src/lib/sentMessage.ts";

const SENDER = "[Sent by the orchestrator in thread orch-1]";

test("plain message stays whole", () => {
  expect(parseSentMessage("  fix the build\n\nthen run tests \n")).toEqual({
    body: "fix the build\n\nthen run tests",
    labeled: false,
  });
});

test("labels without the sender line are not parsed", () => {
  const text = "User message: a\n\nOrchestrator instructions:\n- b";
  expect(parseSentMessage(text)).toEqual({ body: text, labeled: false });
});

test("worker prompt with request on its own line and instructions", () => {
  const text = `${SENDER}\n\nUser message:\nadd a cache tab\n\nOrchestrator instructions:\n- only apps/web\n- no commit`;
  expect(parseSentMessage(text)).toEqual({
    sender: "orch-1",
    body: "add a cache tab",
    labeled: true,
    instructions: "- only apps/web\n- no commit",
  });
});

test("inline request label and no instructions", () => {
  expect(parseSentMessage(`${SENDER}\n\nUser message: polish the screen`)).toEqual({
    sender: "orch-1",
    body: "polish the screen",
    labeled: true,
    instructions: undefined,
  });
});

test("sender without labels falls back to plain text", () => {
  expect(parseSentMessage(`${SENDER}\n\nPlease rerun the checks.`)).toEqual({
    sender: "orch-1",
    body: "Please rerun the checks.",
    labeled: false,
    instructions: undefined,
  });
});

test("instructions only keeps the whole text as the body", () => {
  const text = `${SENDER}\n\nOrchestrator instructions:\n- read thread x`;
  expect(parseSentMessage(text)).toEqual({
    sender: "orch-1",
    body: "Orchestrator instructions:\n- read thread x",
    labeled: false,
  });
});

test("empty instructions section is dropped", () => {
  expect(parseSentMessage(`${SENDER}\nUser message: go\nOrchestrator instructions:`).instructions).toBeUndefined();
});

test("older request and notes labels are read the same way", () => {
  const text = `${SENDER}\n\nUser request:\nadd a cache tab\n\nOrchestrator notes:\n- only apps/web`;
  expect(parseSentMessage(text)).toEqual({
    sender: "orch-1",
    body: "add a cache tab",
    labeled: true,
    instructions: "- only apps/web",
  });
});
