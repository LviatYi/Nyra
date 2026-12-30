import {resolve} from "node:path";
import {pathToFileURL} from "node:url";
import type {NyraContext, Scalar, StrategyState, StrategyStore} from "./sdk";

interface Reference {
    strategyId: string;
    module: string;
    export: string;
}

type Store = StrategyStore & Pick<StrategyState, "setVariable">;

export async function loadProject(
    references: Reference[],
    storage: ((id: string) => Store) | undefined,
    pause: boolean,
) {
    const states = new Map<string, Store>();
    const bindings: {
        callback: (ctx: StrategyState | NyraContext, event: unknown) => unknown;
        ref: Reference;
        state?: Store;
    }[] = [];
    for (const ref of references) {
        const module = await import(pathToFileURL(resolve(ref.module)).href);
        const callback = module[ref.export];
        if (typeof callback !== "function" || callback.constructor.name !== "Function") {
            throw new Error(`${ref.strategyId}: ${ref.module}#${ref.export} must be a synchronous function`);
        }
        if (storage && !states.has(ref.strategyId)) {
            states.set(ref.strategyId, storage(ref.strategyId));
        }
        bindings.push({callback, ref, state: states.get(ref.strategyId)});
    }
    if (pause) debugger;

    function invoke(index: number, event: {stepId?: string; inputs?: unknown} | null,
                    variables: StrategyState["variables"], context?: NyraContext) {
        const binding = bindings[index];
        if (!binding) throw new Error(`Unknown callback ${index}`);
        const {callback, ref, state} = binding;
        let snapshot = Object.freeze(variables);
        const ctx = state ? Object.freeze({
            ...context,
            strategyId: ref.strategyId,
            storage: state,
            get variables() { return snapshot; },
            setVariable(key: string, value: Scalar) {
                state.setVariable(key, value);
                snapshot = Object.freeze({...snapshot, [key]: value});
            },
            stepId: event?.stepId,
            inputs: Object.freeze(event?.inputs ?? {}),
        }) : context;
        if (!ctx) throw new Error("Missing script context");
        const result = callback(ctx, event);
        if (result && typeof (result as PromiseLike<unknown>).then === "function") {
            throw new Error(`${ref.module}#${ref.export} must not return a Promise`);
        }
        return result;
    }

    return {invoke};
}
