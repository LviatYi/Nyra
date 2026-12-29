import { extname, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import type {
    NyraContext,
    NyraProject,
    Strategy,
    StrategyEvent,
    StrategyState,
    StrategyStore,
    TextObservation,
    UiCondition,
} from "./sdk";

type Macro = (context: NyraContext) => unknown;

export interface Handler {
    execute: Macro;
    tipText?: () => string;
    notify?: (event: StrategyEvent) => void | false;
}

interface Subscription {
    index: number;
    timerMs?: number;
    observations: { name: string; condition: UiCondition | TextObservation }[];
}

interface Listener {
    notify(event: StrategyEvent): void | false;

    tipText(): string;

    stop(): void;
}

interface Project {
    handlers: Map<string, Handler>;
    listeners: Listener[];
    subscriptions: Subscription[];
    jobs: unknown[];
    timeoutMs: number;
}

function checkResult<T>(result: T, name: string): T {
    if (result && typeof result === "object" && "then" in result && typeof result.then === "function") {
        throw new Error(`${name} must not return a Promise`);
    }
    return result;
}

function requireSync(fn: unknown, name: string): asserts fn is Macro {
    if (typeof fn !== "function" || fn.constructor.name === "AsyncFunction") {
        throw new Error(`${name} must be a synchronous function`);
    }
}

async function loadMacro(path: string): Promise<Macro> {
    if (![".ts", ".mts"].includes(extname(path))) throw new Error(`Expected a TypeScript file: ${path}`);
    const entry = (await import(pathToFileURL(path).href)).default;
    requireSync(entry, `${path}: default export`);
    return entry;
}

function register(project: NyraProject, storage: (id: string) => StrategyStore): Project {
    if (!Array.isArray(project?.strategies) || !project.strategies.length) {
        throw new Error("Expected a default export with a non-empty strategies array");
    }
    const handlers = new Map<string, Handler>();
    const ids = new Set<string>();
    const listeners: Listener[] = [];
    const subscriptions: Subscription[] = [];
    const jobs = project.strategies.map((strategy: Strategy, index) => {
        const {id, trigger, tipText, reaction, color, icon} = strategy;
        if (typeof id !== "string" || !id.trim() || ids.has(id)) {
            throw new Error(`strategies[${index}] requires a unique, non-empty id: ${id}`);
        }
        ids.add(id);
        const state: StrategyState = Object.freeze({storage: storage(id)});
        const subscription: Subscription = {index, observations: []};
        for (const hook of ["onStart", "onEvent", "onStop"] as const) {
            if (strategy[hook] !== undefined) requireSync(strategy[hook], `${id}.${hook}`);
        }
        checkResult(strategy.onStart?.({
            ...state,
            every(periodMs) {
                if (!Number.isSafeInteger(periodMs) || periodMs < 10 || subscription.timerMs !== undefined) {
                    throw new Error(`${id}: expected one timer of at least 10 ms`);
                }
                subscription.timerMs = periodMs;
            },
            observe(name, condition) {
                if (!name.trim() || name === "trigger" || subscription.observations.some(item => item.name === name)) {
                    throw new Error(`${id}: invalid or duplicate observation name: ${name}`);
                }
                subscription.observations.push({name, condition});
            },
        }), `${id}.onStart`);
        if (strategy.onEvent) subscriptions.push(subscription);
        else if (subscription.timerMs || subscription.observations.length) {
            throw new Error(`${id}: subscriptions require onEvent`);
        }
        const notify = (event: StrategyEvent) => checkResult(strategy.onEvent?.(state, event), `${id}.onEvent`);
        const render = () => {
            const text = typeof tipText === "function" ? tipText(state) : tipText;
            if (typeof text !== "string" || !text.trim()) throw new Error(`${id}: expected non-empty tipText`);
            return text;
        };
        listeners.push({
            notify,
            tipText: render,
            stop: () => checkResult(strategy.onStop?.(state), `${id}.onStop`),
        });
        if (reaction) {
            requireSync(reaction.execute, `${id}.reaction.execute`);
            handlers.set(id, {
                execute: ctx => reaction.execute(Object.freeze({...ctx, ...state})),
                tipText: render,
                notify,
            });
        }
        const tip = {
            text: render(), color, icon,
            reaction: reaction && {hotkey: reaction.hotkey, id},
        };
        if (trigger.kind === "interval") {
            return {type: "interval", interval: trigger.seconds, showTime: trigger.showTime, tip};
        }
        return {type: "initiative", condition: trigger, tip};
    });
    return {jobs, handlers, listeners, subscriptions, timeoutMs: project.timeoutMs ?? 30_000};
}

export async function loadProject(
    entry: string,
    script: string | undefined,
    storage: (id: string) => StrategyStore,
): Promise<Project> {
    if (![".ts", ".mts"].includes(extname(entry))) throw new Error(`Expected a TypeScript project: ${entry}`);
    if (script !== undefined) {
        const handlers = new Map<string, Handler>();
        handlers.set("standalone", {execute: await loadMacro(resolve(script))});
        return {jobs: [], handlers, listeners: [], subscriptions: [], timeoutMs: 30_000};
    }
    const project = (await import(pathToFileURL(entry).href)).default;
    return register(project, storage);
}
