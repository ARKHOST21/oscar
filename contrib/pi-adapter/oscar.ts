/**
 * Oscar — Pi-side adapter.
 *
 * This is the *only* component that touches both protocols:
 *   Pi (extension API)  <->  Oscar harness protocol (JSONL over stdio)
 *
 * It is deliberately thin: spawn Oscar, send one task, relay events, answer
 * approval requests, return the final text. It does not plan, retry, approve
 * on its own, or keep state.
 *
 * Oscar owns the session, policy, and state. This file owns process lifecycle
 * and record forwarding. See docs/harness.md.
 */

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

type Done = {
  ok: boolean;
  text?: string;
  code?: string;
  message?: string;
};

const BIN = () => process.env.OSCAR_BIN ?? "oscar";
const TIMEOUT_MS = Number(process.env.OSCAR_TIMEOUT_MS ?? 600_000);

export default function oscarAdapter(pi: ExtensionAPI) {
  pi.registerTool({
    name: "oscar",
    label: "Oscar",
    description:
      "Delegate one self-contained task to the Oscar agent runtime. Oscar runs in its own process with its own session, approvals, and OS confinement.",
    promptSnippet: "Delegate a task to the Oscar agent runtime",
    promptGuidelines: [
      "Use oscar only when the user explicitly asks to hand a task to Oscar, or when a task should run in a separate confined session.",
      "Pass oscar a complete, self-contained task; it does not see this conversation.",
    ],
    parameters: Type.Object({
      task: Type.String({
        description: "Complete task description. Oscar has no context from this chat.",
      }),
      workspace: Type.Optional(
        Type.String({
          description: "Working directory for Oscar. Defaults to the current project directory.",
        }),
      ),
    }),

    async execute(toolCallId, params, signal, onUpdate, ctx) {
      const cwd = params.workspace ?? ctx.cwd;
      const child = spawn(BIN(), ["serve", "--jsonl"], {
        cwd,
        env: process.env,
        stdio: ["pipe", "pipe", "pipe"],
      });

      let stderr = "";
      child.stderr.setEncoding("utf8");
      child.stderr.on("data", (chunk: string) => {
        stderr += chunk;
        if (stderr.length > 8000) stderr = stderr.slice(-8000);
      });

      const abort = () => {
        if (!child.killed) child.kill("SIGKILL");
      };
      signal?.addEventListener("abort", abort, { once: true });

      const spawnFailed = new Promise<never>((_, reject) => {
        child.once("error", (err: NodeJS.ErrnoException) => {
          reject(
            new Error(
              err.code === "ENOENT"
                ? `oscar binary not found (${BIN()}). Set OSCAR_BIN to its path.`
                : `failed to start oscar: ${err.message}`,
            ),
          );
        });
      });

      const id = `pi-${Date.now().toString(36)}`;
      child.stdin.write(
        JSON.stringify({ type: "command", id, command: "task.run", task: params.task }) + "\n",
      );

      let text = "";
      const lines = createInterface({ input: child.stdout });
      const settled = new Promise<Done>((resolve, reject) => {
        const timer = setTimeout(() => {
          abort();
          reject(new Error(`oscar timed out after ${TIMEOUT_MS} ms`));
        }, TIMEOUT_MS);

        lines.on("line", async (line) => {
          let record: Record<string, unknown>;
          try {
            record = JSON.parse(line);
          } catch {
            return; // never let a malformed line kill the adapter
          }

          if (record.type === "event") {
            const event = String(record.event ?? "");
            if (event === "delta") {
              text += String(record.text ?? "");
              onUpdate?.({
                content: [{ type: "text", text }],
                details: { streaming: true },
              });
            } else if (event === "tool.call") {
              onUpdate?.({
                content: [
                  {
                    type: "text",
                    text: `${text}\n[oscar] ${record.name}: ${record.summary}`.trim(),
                  },
                ],
                details: { tool: record.name },
              });
            } else if (event === "approval.request") {
              // Fail closed: no UI means deny. Oscar also denies on timeout.
              let allow = false;
              if (ctx.hasUI) {
                allow = await ctx.ui.confirm(
                  "Oscar wants approval",
                  `${record.name}: ${record.summary}`,
                );
              }
              child.stdin.write(
                JSON.stringify({
                  type: "command",
                  approval_id: record.approval_id,
                  decision: allow ? "allow" : "deny",
                  reason: allow ? undefined : "denied in Pi (no UI or user declined)",
                }) + "\n",
              );
            }
            return;
          }

          if (record.type === "response" && record.event === "done") {
            clearTimeout(timer);
            resolve(record as unknown as Done);
          }
        });
      });

      let done: Done;
      try {
        done = await Promise.race([settled, spawnFailed]);
      } finally {
        signal?.removeEventListener("abort", abort);
        lines.close();
        child.stdin.end();
        if (!child.killed) child.kill("SIGTERM");
        setTimeout(() => {
          if (!child.killed && child.exitCode === null) child.kill("SIGKILL");
        }, 2000).unref?.();
      }

      const body = done.ok
        ? done.text ?? text
        : `Oscar failed (${done.code ?? "unknown"}): ${done.message ?? "no message"}\n${stderr.slice(-2000)}`;

      return {
        content: [{ type: "text" as const, text: body }],
        details: {
          ok: done.ok,
          session: id,
          stderrTail: stderr.slice(-500),
        },
      };
    },
  });
}
