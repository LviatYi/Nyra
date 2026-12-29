import {resolve} from "node:path";
import {pathToFileURL} from "node:url";
import type {NyraContext, NyraProject, Strategy, StrategyStore} from "./sdk";

type Callback = (ctx: unknown, event: unknown) => unknown;
type Binding = {receiver: unknown; callback: Callback};
const hooks = ["onStart", "onObservation", "onTimer", "onSelected", "onCompleted", "onFailed", "onStop"] as const;

function bind(table: Map<string, Binding>, name: string, receiver: unknown, callback: unknown) {
    if (typeof callback !== "function" || callback.constructor.name === "AsyncFunction") {
        throw new Error(`${name} must be a synchronous function`);
    }
    table.set(name, {receiver, callback: callback as Callback});
}

export async function loadProject(
    entry: string,
    script: string | undefined,
    storage: (id: string) => StrategyStore,
    pause: boolean,
) {
    const exported = (await import(pathToFileURL(script === undefined ? entry : resolve(script)).href)).default;
    if (pause) debugger;
    const bindings: Map<string, Binding>[] = [];
    const states: {readonly storage: StrategyStore}[] = [];

    const fields = new Set(["id", "trigger", "tipText", "reaction", "color", "icon", "timerMs", "tipRefreshMs", "observations", ...hooks]);
    function describe(strategy: Strategy) {
        const {id, trigger, tipText, reaction, color, icon, timerMs, tipRefreshMs, observations} = strategy;
        for (const key of Object.keys(strategy)) {
            if (!fields.has(key)) throw new Error(`Unknown strategy field ${id}.${key}`);
        }
        const table = new Map<string, Binding>();
        for (const name of hooks) {
            if (strategy[name] !== undefined) bind(table, name, strategy, strategy[name]);
        }
        if (typeof tipText === "function") bind(table, "tipText", strategy, tipText);
        if (reaction !== undefined) bind(table, "execute", reaction, reaction.execute);
        bindings.push(table);
        states.push(Object.freeze({storage: storage(id)}));
        return {
            id, trigger, color, icon, timerMs, tipRefreshMs, observations,
            hotkey: reaction?.hotkey,
            tipText: typeof tipText === "function" ? undefined : tipText,
            callbacks: [...table.keys()],
        };
    }

    function invoke(index: number, name: string, event: unknown, context?: NyraContext) {
        const binding = bindings[index]?.get(name);
        if (!binding) throw new Error(`Unknown callback ${index}.${name}`);
        const state = states[index];
        const ctx = context ? Object.freeze({...context, ...state}) : state;
        const result = binding.callback.call(binding.receiver, ctx, event);
        if (result && typeof (result as PromiseLike<unknown>).then === "function") {
            throw new Error(`${name} must not return a Promise`);
        }
        return result;
    }

    if (script !== undefined) {
        const table = new Map<string, Binding>();
        bind(table, "execute", undefined, exported);
        bindings.push(table);
        return {invoke, strategies: []};
    }
    const project: NyraProject = exported;
    if (!Array.isArray(project?.strategies)) throw new Error("Expected a project with a strategies array");
    return {invoke, strategies: project.strategies.map(describe), timeoutMs: project.timeoutMs};
}
