import { Plugin } from "@opencode/plugin/tui"
import { execFile } from "node:child_process";
import { appendFile } from "node:fs";

// TUI counterpart of ./plugins/opencode-notify.js: same triggers, same
// `opencode-notify enqueue` binary, but subscribed from the terminal client
// instead of the server.
//
// Plugin console output is captured in an internal ring buffer and never
// reaches stdout or share/opencode/log, so log to a file directly.
const LOG = "/tmp/opencode-notify-tui.log";
const log = (message, extra) => {
    return
    try {
        const msg = `${new Date().toISOString()} [opencode-notify-tui] ${message}` +
            (extra === undefined ? ": no extra : \n" : ` ${JSON.stringify(extra ?? null)}\n`);

        appendFile(LOG, msg, () => {
            // Do not let logging errors affect OpenCode.
        });
    } catch {
        // Do not let logging errors affect OpenCode.
    }
};

// Events the TUI can receive, corrected to the real v2 event enum:
// `session.failed` and `question.v2.asked` are not real event types (unknown
// types are ignored with a warning). Questions are asked through forms in v2
// (there is no question.* event), so `form.created` stands in for
// `question.v2.asked`; `session.execution.failed` and `permission.asked` are
// the other two events those names were standing in for.
const EVENTS = [
    "session.execution.started",
    "session.execution.succeeded",
    "session.idle",
    "session.execution.failed",
    "form.created",
    "permission.asked",
];

// Finishing events are suppressed for subagent sessions (only the master
// session's finish notifies). Ask events never are: a question or permission
// prompt blocks the session until answered, so it is always worth a
// notification, whoever asked.
const FINISH_EVENTS = new Set([
    "session.execution.succeeded",
    "session.idle",
    "session.execution.failed",
]);

export default Plugin.define({
    id: "opencode-notify-tui",

    setup(context) {
        const notifyBin =
            process.env.OPENCODE_NOTIFY_BIN ||
            `/home/other/.local/bin/opencode-notify`;

        log("setup", context.location ?? context.data.location.default());

        // Session relationships and execution state, tracked from the event
        // stream. context.data.session.get reads the TUI cache, which is
        // filled asynchronously after session.created (and, at startup, only
        // for root sessions), so a child that is already finishing can be
        // missing from it. The events carry the same facts synchronously and
        // are used as the fallback.
        const parentOf = new Map();
        const running = new Set();
        const terminal = new Set();

        const sessionParent = (sessionID) => {
            const cached = context.data.session.get(sessionID);
            if (cached) return cached.parentID;
            return parentOf.get(sessionID);
        };

        const isRunning = (sessionID) =>
            running.has(sessionID) || context.data.session.status(sessionID) === "running";

        // A session's turn can end while its subagents still run; each child
        // report wakes it again, so the first success is not its final one.
        // Only direct children count: a grandchild reports to its own parent.
        const hasRunningChild = (sessionID) => {
            if (!sessionID || sessionID === "unknown") return false;
            // family() is the cache index; the running set also catches a
            // child the cache has not synced yet.
            for (const child of context.data.session.family(sessionID)) {
                if (child !== sessionID && sessionParent(child) === sessionID && isRunning(child)) return true;
            }
            for (const child of running) {
                if (sessionParent(child) === sessionID) return true;
            }
            return false;
        };

        // A finished turn emits several events at once (execution.succeeded,
        // then idle, ...), so one notification per session per window. Same
        // 10s window as the server plugin.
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

        // The TUI caches sessions locally, so this is a synchronous cache read
        // rather than the server round-trip the server plugin needs.
        const resolveDirectory = (sessionID) => {
            if (sessionID && sessionID !== "unknown") {
                try {
                    const directory = context.data.session.get(sessionID)?.location?.directory;
                    if (directory) return directory;
                } catch (error) {
                    log("Could not load session location", error instanceof Error ? error.message : error);
                }
            }
            return context.location?.directory ?? context.data.location.default()?.directory ?? "unknown";
        };

        // Display-only: the human-readable session name at notification
        // time. Empty for an unknown session; the message text falls back
        // to the raw ID then. close always keys on the session ID.
        const resolveSessionTitle = (sessionID) => {
            if (sessionID && sessionID !== "unknown") {
                try {
                    return context.data.session.get(sessionID)?.title ?? "";
                } catch (error) {
                    log("Could not load session title", error instanceof Error ? error.message : error);
                }
            }
            return "";
        };

        // Subagent (child) sessions carry a parentID; the master session does
        // not. Suppressed so only the master session's finish notifies.
        //
        // The cache is preferred, but session.created already recorded the
        // parent link in parentOf before the TUI's async sync can race a
        // short-lived child's finish. Unknown sessions still fail open
        // (notify), since silencing a master session is worse.
        const isSubagent = (sessionID) => {
            if (!sessionID || sessionID === "unknown") return false;
            try {
                return Boolean(sessionParent(sessionID));
            } catch (error) {
                log("Could not load session for subagent check", error instanceof Error ? error.message : error);
                return false;
            }
        };

        // Sessions with a notification this TUI enqueued that may still be
        // on the user's desktop, as sessionID -> time enqueued. When the
        // user comes back to such a session in a focused terminal, its
        // notifications are closed again. Entries older than CLOSE_TTL are
        // dropped: desktop notifications expire on their own, so closing
        // them by then is pointless. Tracking is per TUI on purpose — the
        // queue directory, not this map, is what the consumer acts on.
        const CLOSE_TTL = 5 * 60 * 1000;
        const outstanding = new Map();

        const pruneOutstanding = () => {
            const now = Date.now();
            for (const [sessionID, enqueuedAt] of outstanding) {
                if (now - enqueuedAt > CLOSE_TTL) outstanding.delete(sessionID);
            }
        };

        // Ask the consumer to dismiss everything the session still has on
        // screen: close removes queued notifications for the session and
        // forwards a close request for the ones already displayed.
        const closeNotifications = (sessionID) => {
            outstanding.delete(sessionID);
            execFile(notifyBin, ["close", "-session", sessionID], (error) => {
                if (error) log("Could not close notification", error.message);
                else log(`closed for ${sessionID}`);
            });
        };

        // Mirror of shouldNotify: the notification closes when the user is
        // looking at the session that raised it, in a focused terminal.
        const isViewedAndFocused = (sessionID) => {
            const current = getActiveSession();
            return current.type === "session" && current.sessionID === sessionID && focused;
        };

        // Close the session's notification if one is outstanding and the
        // user has come back to it. Called whenever focus or the viewed
        // session changes. Several TUIs may enqueue the same event; each
        // closes what it raised, and the consumer treats a close for a
        // session with nothing displayed as a no-op.
        const maybeClose = (sessionID) => {
            if (!sessionID || sessionID === "unknown") return;
            pruneOutstanding();
            if (!outstanding.has(sessionID)) return;
            if (!isViewedAndFocused(sessionID)) return;
            closeNotifications(sessionID);
        };

        // Notify every session, including the one on screen: the caller wants
        // the same coverage the server plugin gives.
        const notify = (sessionID, type) => {
            if (isDuplicate(sessionID)) return;

            const directory = resolveDirectory(sessionID);
            const sessionTitle = resolveSessionTitle(sessionID);
            const named = sessionTitle ? `Session "${sessionTitle}"` : `Session ${sessionID}`;
            const title = "OpenCode";
            const asking = type === "form.created" || type === "permission.asked";
            const failed = type === "session.execution.failed";
            const message = asking
                ? `${named} needs input\n${directory}`
                : failed
                ? `${named} failed\n${directory}`
                : `${named} finished\n${directory}`;

            const args = ["enqueue", "-session", sessionID];
            if (sessionTitle) args.push("-session-title", sessionTitle);
            args.push(title, message);

            // execFile passes argv directly: no shell, so the newline and
            // spaces in the message stay one argument. -session records the
            // owner so close can dismiss the notification later.
            execFile(notifyBin, args, (error) => {
                if (error) {
                    log("Could not enqueue notification", error.message);
                    return;
                }
                outstanding.set(sessionID, Date.now());
                log(`enqueued for ${sessionID}`);
            });
        };

        function getActiveSession() {
            return context.ui.router.current()
            //const tab = context.ui.tabs.list().find((tab) => tab.active)
            //return { 
            //    tabsEnabled: context.ui.tabs.enabled(),
            //    tabs: context.ui.tabs.list(),
            //    tab,
            //}
        }

        let focused = false;

        const onBlur = () => {
            log("on blur", getActiveSession());
            focused = false;
        }

        const onFocus = () => {
            log("on focus", getActiveSession());
            focused = true;
            maybeClose(getActiveSession()?.sessionID);
        }

        const shouldNotify = (envSessionID) => {
            const current = getActiveSession()
            if (current.type !== 'session') {
                // we are on the home page and the tab emiting is clearly not active
                return true
            }
            if (current.sessionID !== envSessionID) {
                // if it's not active viewing tab just emit
                return true
            }
            if (!focused) {
                // if current window is active, but not in focus. then emit
                // in another tmux window or session
                return true
            }
            return false
        }

        const stops = [];
        
        context.renderer.on("blur", onBlur)
        context.renderer.on("focus", onFocus)

        for (const type of EVENTS) {
            stops.push(
                context.data.on(type, (event) => {
                    // OpenCode v2 events expose their payload under `data`;
                    // form.created nests the session inside the form.
                    const sessionID =
                        event?.data?.sessionID ??
                        event?.data?.info?.id ??
                        event?.data?.form?.sessionID ??
                        "unknown";
                    
                    log("event", { type, sessionID });

                    if (type === "session.execution.started") {
                        running.add(sessionID);
                        terminal.delete(sessionID);
                        return;
                    }

                    if (FINISH_EVENTS.has(type)) {
                        running.delete(sessionID);

                        // One notification per execution: a turn emits more
                        // than one terminal event (succeeded, then idle, ...).
                        if (terminal.has(sessionID)) {
                            log("skipping repeated finish", { type, sessionID });
                            return;
                        }

                        // Subagent finishes never notify: only the master
                        // session does. Questions and permission prompts
                        // always do, whoever asked.
                        if (isSubagent(sessionID)) {
                            terminal.add(sessionID);
                            log("skipping subagent session", { type, sessionID });
                            return;
                        }

                        // A running child wakes this session again, so this
                        // success is not its final one. Do not mark it
                        // terminal: the wake's own success must notify.
                        if (hasRunningChild(sessionID)) {
                            log("skipping parent with running child", { type, sessionID });
                            return;
                        }

                        terminal.add(sessionID);
                    }

                    // notify when not viewing the session
                    if (shouldNotify(sessionID))
                        notify(sessionID, type);
                }),
            );
        }

        // session.created carries parentID, so the parent link is known
        // before the TUI's asynchronous session sync completes.
        stops.push(
            context.data.on("session.created", (event) => {
                const sessionID = event?.data?.sessionID;
                if (!sessionID) return;
                const parentID = event?.data?.parentID;
                if (parentID) parentOf.set(sessionID, parentID);
                else parentOf.delete(sessionID);
            }),
        );

        stops.push(
            context.data.on("session.deleted", (event) => {
                const sessionID = event?.data?.sessionID;
                if (!sessionID) return;
                parentOf.delete(sessionID);
                running.delete(sessionID);
                terminal.delete(sessionID);
            }),
        );

        // Switching tabs while the terminal stays focused fires no focus
        // event, so also close on the event OpenCode sends when a session
        // is opened or focused.
        stops.push(
            context.data.on("session.viewed", (event) => {
                maybeClose(event?.data?.sessionID);
            }),
        );

        return () => {
            for (const stop of stops) stop();
        };
    },
});
