import {resolve} from "node:path";
import {pathToFileURL} from "node:url";
import type {NyraContext, StrategyState, StrategyStore} from "./sdk";

interface Reference {
    strategyId: string;
    module: string;
    export: string;
}

type Store = StrategyStore;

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

    function invoke(index: number, event: {stepId?: string; outputs?: unknown} | null,
                    activation: Pick<StrategyState, "capturedAt" | "triggeredAt" | "samples" | "active">, context?: NyraContext) {
        const binding = bindings[index];
        if (!binding) throw new Error(`Unknown callback ${index}`);
        const {callback, ref, state} = binding;
        const ctx = state ? Object.freeze({
            ...context,
            ...activation,
            strategyId: ref.strategyId,
            taskId: ref.strategyId,
            state,
            storage: state,
            stepId: event?.stepId,
            outputs: Object.freeze(event?.outputs ?? {}),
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
