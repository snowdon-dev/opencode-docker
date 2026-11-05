import { Plugin } from "@opencode/plugin"
import { appendFile } from "node:fs";

// Plugin console output is captured in an internal ring buffer and never
// reaches stdout or share/opencode/log, so log to a file directly.
// Plugin console output is captured in an internal ring buffer and never
// reaches stdout or share/opencode/log, so log to a file directly.
const LOG = "/tmp/opencode-notify.log";
const log = async (message, extra) => {
  try {
      const msg = `${new Date().toISOString()} [opencode-notify] ${message}` +
        (extra === undefined ? "\n" : ` ${JSON.stringify(extra ?? null)}\n`);

      appendFile(LOG, msg, err => {
          if (err) throw err;
          console.log('The "data to append" was appended to file!');
        });
  } catch {
    // Do not let logging errors affect OpenCode.
  }
};

export default Plugin.define({
  id: "opencode-notify",

  async setup(ctx) {
    const notifyBin =
      process.env.OPENCODE_NOTIFY_BIN ||
      `/usr/local/bin/opencode-notify`;

    const controller = new AbortController();
    await log("setup", ctx.location);

    const logError = async (message, error) => {
      try {
        await log(message, error instanceof Error ? error.message : error);
      } catch {
        // Do not let logging errors affect OpenCode.
      }
    };

    // Resolve the directory and display title of the session that raised an
    // event. In OpenCode v2, `ctx.location` describes where this plugin
    // instance was loaded and stays fixed for the lifetime of that instance.
    // Relying on it for per-event data therefore goes stale when the user
    // switches tmux sessions (the same server/plugin instance keeps running).
    // The session itself carries its own location and title, so fetch them
    // for each event. The title is display-only; notifications are always
    // closed by session ID.
    const resolveSession = async (sessionID) => {
      const fallback = {
        directory: ctx.location?.directory ?? "unknown",
        title: "",
      };
      if (sessionID && sessionID !== "unknown") {
        try {
          const session = await ctx.session.get({ sessionID });
          return {
            directory: session?.location?.directory ?? fallback.directory,
            title: session?.title ?? "",
          };
        } catch (error) {
          await logError("Could not load session info", error);
        }
      }
      return fallback;
    };

    // Subagent (child) sessions carry a parentID; the master session does
    // not. Suppressed so only the master session's finish notifies. Unlike
    // the TUI plugin this is a live server round-trip rather than a local
    // cache read, so there is no staleness window: the parentID is always
    // authoritative. Unknown session IDs fail open (still notify).
    const isSubagent = async (sessionID) => {
      if (!sessionID || sessionID === "unknown") return false;
      try {
        const session = await ctx.session.get({ sessionID });
        return Boolean(session?.parentID);
      } catch (error) {
        await logError("Could not load session for subagent check", error);
        return false;
      }
    };

    // In OpenCode v2 a finished turn is reported as
    // `session.execution.succeeded`; failures as `session.execution.failed`.
    // Questions are asked through forms in v2 (there is no question.* event),
    // so `form.created` stands in for the question event. `session.idle` is
    // deprecated and not reliably emitted (see opencode issue #55358), which
    // is why notifications stopped firing after switching tmux sessions.
    // Subscribe to the v2 events and keep `session.idle` for backward
    // compatibility.
    const FINISH_EVENTS = new Set([
        "session.execution.succeeded",
        "session.idle",
        "session.execution.failed",
    ]);
    const recentlyHandled = new Map();
    const isDuplicate = (sessionID) => {
      const now = Date.now();
      const last = recentlyHandled.get(sessionID);
      if (last && now - last < 10000) return true;
      recentlyHandled.set(sessionID, now);
      // Prune stale entries to avoid unbounded growth.
      for (const [id, ts] of recentlyHandled) {
        if (now - ts > 60000) recentlyHandled.delete(id);
      }
      return false;
    };

    void (async () => {
        const events = []
        events.push("session.execution.succeeded")
        events.push("session.execution.failed")
        events.push("session.idle")
        events.push("form.created")
        events.push("permission.asked")
      try {
        for await (const event of ctx.event.subscribe({
          types: events,
          signal: controller.signal,
        })) {
            
          // OpenCode v2 events expose their payload under `data` (not
          // `properties`, as in v1); form.created nests the session inside
          // the form.
          const sessionID =
            event?.data?.sessionID ??
            event?.data?.info?.id ??
            event?.data?.form?.sessionID ??
            event?.properties?.sessionID ??
            event?.properties?.info?.id ??
            "unknown";

            const current = ctx.sessions.current()
            const isCurrentSession = current?.id === sessionID

            await log("event", event)
            await log("data", {isCurrentSession})

          // Subagent finishes never notify: only the master session does.
          // Questions and permission prompts always do, whoever asked.
          if (FINISH_EVENTS.has(event?.type) && (await isSubagent(sessionID))) {
            await log("skipping subagent session", { type: event?.type, sessionID });
            continue;
          }

          const asking = event?.type === "form.created" || event?.type === "permission.asked";
          // Questions/permission prompts are not deduped against prior finish
          // events: they need to notify even if the session just finished.
          if (!asking && isDuplicate(sessionID)) continue;

          const session = await resolveSession(sessionID);
          const named = session.title ? `Session "${session.title}"` : `Session ${sessionID}`;
          const title = "OpenCode";
          const asking = event?.type === "form.created" || event?.type === "permission.asked";
          const failed = event?.type === "session.execution.failed";
          const message = asking
            ? `${named} needs input\n${session.directory}`
            : failed
            ? `${named} failed\n${session.directory}`
            : `${named} finished\n${session.directory}`;

          const args = ["enqueue", "-session", sessionID];
          if (session.title) args.push("-session-title", session.title);
          args.push(title, message);

          try {
            await Bun.$`${notifyBin} ${args}`;
            await log(`enqueued for ${sessionID}`);
          } catch (error) {
            await logError("Could not enqueue notification", error);
          }
        }
      } catch (error) {
        if (!controller.signal.aborted) {
          await logError("Event subscription failed", error);
        }
      }
    })();

    return () => controller.abort();
  },
});
