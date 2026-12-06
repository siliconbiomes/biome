import { execFile } from "node:child_process";

function runBiomeHook(event: string, payload: Record<string, unknown>): Promise<string | null> {
  if (process.env.BIOME_INTERNAL_CALL === "1") return Promise.resolve(null);
  return new Promise((resolve) => {
    try {
      const child = execFile(
        "bio",
        ["plugin", "hook", "pi", event],
        {
          encoding: "utf8",
          timeout: 10_000,
          maxBuffer: 8 * 1024 * 1024,
        },
        (err, stdout) => {
          if (err) {
            resolve(null);
            return;
          }
          try {
            const raw = (stdout ?? "").trim();
            if (!raw) {
              resolve(null);
              return;
            }
            const parsed = JSON.parse(raw);
            resolve(typeof parsed?.text === "string" && parsed.text.length > 0 ? parsed.text : null);
          } catch {
            resolve(null);
          }
        },
      );
      child.stdin?.end(JSON.stringify(payload));
    } catch {
      resolve(null);
    }
  });
}

function wrapUntrustedUpdates(text: string): string {
  const safe = text.replace(/<\s*\/?\s*untrusted-biome-updates\b[^>]*>/gi, (m) =>
    m.replace(/</g, "&lt;").replace(/>/g, "&gt;"),
  );
  return `<untrusted-biome-updates>\n${safe}\n</untrusted-biome-updates>`;
}

export default function biomeExtension(pi: any) {
  let startedSession: string | null = null;

  pi.on("before_agent_start", async (event: any, ctx: any) => {
    const sessionId =
      ctx?.sessionManager?.getSessionId?.() ??
      ctx?.sessionId ??
      event?.sessionId ??
      `pi-${process.pid}`;
    const cwd = ctx?.cwd ?? process.cwd();
    const injections: string[] = [];

    if (startedSession !== sessionId) {
      startedSession = sessionId;
      const startText = await runBiomeHook("session-start", {
        session_id: sessionId,
        cwd,
      });
      if (startText) injections.push(startText);
    }

    const updatesText = await runBiomeHook("pre-invocation", {
      session_id: sessionId,
      cwd,
    });
    if (updatesText) {
      injections.push(wrapUntrustedUpdates(updatesText));
    }

    if (injections.length === 0) return;
    const joined = injections.join("\n\n");
    return { message: { customType: "biome-context", content: joined, display: false } };
  });

  pi.on("tool_result", async (event: any, ctx: any) => {
    const sessionId =
      ctx?.sessionManager?.getSessionId?.() ??
      ctx?.sessionId ??
      startedSession ??
      `pi-${process.pid}`;
    const cwd = ctx?.cwd ?? process.cwd();
    const updatesText = await runBiomeHook("post-tool-use", {
      session_id: sessionId,
      cwd,
      tool_name: event?.toolName,
    });
    if (!updatesText) return;
    const existing = Array.isArray(event?.content) ? event.content : [];
    return {
      content: [...existing, { type: "text", text: `\n${wrapUntrustedUpdates(updatesText)}` }],
    };
  });
}
