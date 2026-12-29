import {Console} from "node:console";
import {readSync, writeSync} from "node:fs";
import {fileURLToPath} from "node:url";
import {loadProject, type Handler} from "./project";
import distribution from "./bun.json";
import {createContext as createSdkContext, type NyraContext, type StrategyStore, type StoredValue} from "./sdk";

const protocolVersion = 7;
const args = process.argv.slice(2);
type Project = Awaited<ReturnType<typeof loadProject>>;
let project: Project;
const exit: (code: number) => never = process.exit.bind(process);
const readBuffer = Buffer.allocUnsafe(4096);
let input = Buffer.alloc(0);
let fatalExiting = false;

interface RunSession {
    runId: string;
    acceptingCalls: boolean;
    nextRequestId: number;
}

let activeRun: RunSession | undefined;

// stdout belongs exclusively to the lifecycle and SDK protocol.
Object.defineProperty(globalThis, "console", {
    value: new Console(process.stderr, process.stderr),
    writable: true,
    enumerable: true,
    configurable: true,
});

function errorText(error: unknown): string {
    return String(error instanceof Error ? error.stack ?? error.message : error).slice(0, 2000);
}

function writeMessage(message: object): void {
    const bytes = Buffer.from(JSON.stringify(message) + "\n");
    let offset = 0;
    while (offset < bytes.length) {
        const written = writeSync(1, bytes, offset, bytes.length - offset);
        if (written === 0) throw new Error("Host output channel has been closed");
        offset += written;
    }
}

function readLine(): string {
    while (true) {
        const newline = input.indexOf(10);
        if (newline !== -1) {
            if (newline > 16 * 1024) throw new Error("Host message exceeds 16 KiB");
            const line = input.subarray(0, newline).toString("utf8");
            input = input.subarray(newline + 1);
            return line.replace(/\r$/, "");
        }
        if (input.length > 16 * 1024) throw new Error("Host message exceeds 16 KiB");
        const bytesRead = readSync(0, readBuffer, 0, readBuffer.length, null);
        if (bytesRead === 0) throw new Error("Host input channel has been closed");
        input = Buffer.concat([input, readBuffer.subarray(0, bytesRead)]);
    }
}

function fatal(error: unknown): never {
    if (fatalExiting) exit(1);
    fatalExiting = true;
    try {
        const session = activeRun;
        if (session) {
            session.acceptingCalls = false;
            writeMessage({
                version: protocolVersion,
                runId: session.runId,
                event: "failed",
                error: errorText(error),
            });
        } else {
            console.error(errorText(error));
        }
    } finally {
        exit(1);
    }
}

process.on("uncaughtException", fatal);
process.on("unhandledRejection", (error) => fatal(error ?? "Unhandled rejection"));
process.stderr.on("error", () => exit(1));

const internalPaths = [import.meta.url, "./sdk.ts", "./project.ts"]
    .map(path => fileURLToPath(new URL(path, import.meta.url)).replaceAll("\\", "/").toLowerCase());

function captureSourceLine(): number {
    for (const frame of new Error().stack?.split("\n").slice(1) ?? []) {
        const normalized = frame.replaceAll("\\", "/").toLowerCase();
        if (internalPaths.some(path => normalized.includes(path))) continue;
        const location = /\.(?:m?ts):(\d+):\d+\)?$/.exec(normalized);
        if (location) return Number(location[1]);
    }
    throw new Error("Unable to locate the strategy source line");
}

function createStorage(strategyId: string): StrategyStore {
    function request(kind: string, key?: string, value?: StoredValue) {
        if (kind !== "open" && kind !== "flush" && (typeof key !== "string" || !key)) {
            throw new Error("Expected a non-empty storage key");
        }
        if (kind === "set" && value === undefined) throw new Error("Cannot store undefined");
        writeMessage({version: protocolVersion, event: "storage", strategyId, operation: {kind, key, value}});
        const result = JSON.parse(readLine());
        if (result.version !== protocolVersion || result.event !== "storageResult" || typeof result.ok !== "boolean") {
            throw new Error("Invalid storage response");
        }
        if (!result.ok) throw new Error(result.error);
        return result.value;
    }
    request("open");
    return Object.freeze({
        get: (key: string) => request("get", key),
        set: (key: string, value: StoredValue) => request("set", key, value),
        delete: (key: string) => request("delete", key),
        flush: () => request("flush"),
    });
}

function receive(): any {
    while (true) {
        const message = JSON.parse(readLine());
        if (message?.version !== protocolVersion) throw new Error("Unexpected protocol version");
        if (message.event !== "dispatch") return message;
        const listener = project.listeners[message.index];
        if (!listener) throw new Error(`Unknown strategy index: ${message.index}`);
        const reply = {version: protocolVersion, event: "handled", index: message.index};
        try {
            listener.notify(message.signal);
            writeMessage({...reply, tipText: listener.tipText()});
        } catch (error) {
            writeMessage({...reply, error: errorText(error)});
        }
    }
}

function callHost(session: RunSession, method: string, args: unknown[]): void {
    if (activeRun !== session || !session.acceptingCalls || fatalExiting) {
        throw new Error("SDK calls are not allowed after the macro entry returns");
    }
    const id = session.nextRequestId;
    writeMessage({
        version: protocolVersion,
        runId: session.runId,
        event: "call",
        requestId: id,
        instruction: {line: captureSourceLine(), method, args},
    });
    session.nextRequestId += 1;
    let response: any;
    try {
        response = receive();
        if (!response || response.version !== protocolVersion || response.runId !== session.runId ||
            response.event !== "response" || response.requestId !== id ||
            typeof response.ok !== "boolean" ||
            (response.ok ? response.error !== undefined : typeof response.error !== "string") ||
            Object.keys(response).some((key) => ![
                "version", "runId", "event", "requestId", "ok", "error",
            ].includes(key))) {
            throw new Error("Invalid SDK response from host");
        }
    } catch (error) {
        fatal(error);
    }
    if (!response.ok) throw new Error(response.error);
}

function createContext(session: RunSession): NyraContext {
    return createSdkContext({
        runId: session.runId,
        execute: (step) => callHost(session, "execute", [step]),
        log: (message) => callHost(session, "log", [message]),
        delay: (durationMs) => callHost(session, "delay", [durationMs]),
    });
}

function executeMacro(handler: Handler, runId: string): void {
    const session: RunSession = {
        runId,
        acceptingCalls: true,
        nextRequestId: 1,
    };
    activeRun = session;
    let failure: unknown;
    let tipText: string | undefined;
    let skipped = false;
    try {
        skipped = handler.notify?.({kind: "selected", runId}) === false;
        if (!skipped) {
            const result = handler.execute(createContext(session));
            if (result && typeof (result as PromiseLike<unknown>).then === "function") {
                throw new Error("Macro entry must not return a Promise; use synchronous SDK calls");
            }
        }
    } catch (error) {
        failure = error ?? "Macro failed";
    } finally {
        session.acceptingCalls = false;
    }

    try {
        if (!skipped) {
            handler.notify?.(failure === undefined
                ? {kind: "completed", runId}
                : {kind: "failed", runId, error: errorText(failure)});
        }
        tipText = handler.tipText?.();
    } catch (error) {
        failure ??= error ?? "Failed to compute tipText";
    }
    writeMessage({
        version: protocolVersion,
        runId,
        event: failure === undefined ? (skipped ? "skipped" : "completed") : "failed",
        tipText,
        ...(failure === undefined ? {} : {error: errorText(failure)}),
    });
    activeRun = undefined;
}

async function runRunner([entry, script]: string[]): Promise<void> {
    try {
        if (Bun.version !== distribution.version) {
            throw new Error(`Expected bundled Bun ${distribution.version}, got ${Bun.version}`);
        }
        project = await loadProject(entry, script, createStorage);
    } catch (error) {
        writeMessage({version: protocolVersion, event: "startupFailed", error: errorText(error)});
        exit(1);
    }
    writeMessage({
        version: protocolVersion, event: "ready", jobs: project.jobs,
        timeoutMs: project.timeoutMs, subscriptions: project.subscriptions,
    });
    while (true) {
        const message = receive();
        if (message.event === "shutdown") {
            for (const listener of project.listeners) {
                try {
                    listener.stop();
                } catch (error) {
                    console.error(errorText(error));
                }
            }
            writeMessage({version: protocolVersion, event: "stopped"});
            return;
        }
        if (message.event !== "run" || Object.keys(message).some((key) => ![
                "version", "event", "runId", "strategyId",
            ].includes(key)) || typeof message.runId !== "string" ||
            typeof message.strategyId !== "string") {
            throw new Error("Invalid run command");
        }
        const handler = project.handlers.get(message.strategyId);
        if (!handler) throw new Error(`Unknown strategy: ${message.strategyId}`);
        executeMacro(handler, message.runId);
    }
}

try {
    if (readLine() !== "start") throw new Error("Invalid host handshake");
    await runRunner(args);
} catch (error) {
    fatal(error);
}
