import type {
    ActionStep,
    AfterAction,
    ClickRepeatOption,
    DelayCondition,
    ImageCondition as NativeImageCondition,
    ImagePosition,
    InputAction,
    NyraContext as NativeContext,
    Region,
    ScreenPoint,
    TextObservation,
} from "./context";

export type {
    ActionStep, AfterAction, CaptureTarget, DelayCondition, InputAction,
    ImageAnchor, ImagePosition, MonitorConfig, PositionUnit, Region, ScreenPoint, TextObservation,
} from "./context";

/** Position and region are mutually exclusive. */
export type ImageSearch =
    | {kind: "position"; position: ImagePosition; region?: never}
    | {kind: "region"; region: Region; position?: never};
export type ImageCondition = Omit<NativeImageCondition, "search"> & {search?: ImageSearch};

/** Image conditions contain their target, template and matching settings directly. */
export type UiCondition = DelayCondition | ImageCondition;

export type StoredValue = string | number | boolean | null | StoredValue[] | { [key: string]: StoredValue };

export interface StrategyStore {
    get(key: string): StoredValue | undefined;

    set(key: string, value: StoredValue): void;

    delete(key: string): void;

    flush(): void;
}

export interface StrategyState {
    readonly storage: StrategyStore;
}

export type StrategyContext = NyraContext & StrategyState;

export type Observation = UiCondition | TextObservation;

export function text(options: Omit<TextObservation, "kind">): TextObservation {
    return {...options, kind: "text"};
}

export type ObservationStatus = "matched" | "notMatched" | "unknown" | "error";

export type ObservationEvent =
    | { kind: "condition"; name: string; status: ObservationStatus; previous: boolean | null; capturedAt: number }
    | { kind: "text"; name: string; capturedAt: number; status: "read"; text: string }
    | { kind: "text"; name: string; capturedAt: number; status: "empty" | "unknown" | "error"; text: null };

interface Interval {
    kind: "interval";
    seconds: number;
    showTime: number;
}

export interface Strategy {
    id: string;
    trigger: Interval | UiCondition;
    tipText: string | ((state: StrategyState) => string);

    observations?: Readonly<Record<string, Observation>>;
    timerMs?: number;
    tipRefreshMs?: number;

    onStart?(ctx: StrategyState): void;
    onObservation?(ctx: StrategyState, event: ObservationEvent): void;
    onTimer?(ctx: StrategyState, event: {elapsedMs: number}): void;
    onSelected?(ctx: StrategyState, event: {runId: string}): void | false;
    onCompleted?(ctx: StrategyState, event: {runId: string}): void;
    onFailed?(ctx: StrategyState, event: {runId: string; error: string}): void;
    onStop?(ctx: StrategyState): void;

    color?: string;
    icon?: string;
    reaction?: {
        hotkey: string;
        execute(ctx: StrategyContext): void;
    };
}

export interface NyraProject {
    strategies: readonly Strategy[];
    timeoutMs?: number;
}

export function defineNyra(project: NyraProject): NyraProject {
    return project;
}

export function defineStrategy(strategy: Strategy): Strategy {
    return strategy;
}

export function interval(seconds: number, showTime = seconds): Interval {
    return {kind: "interval", seconds, showTime};
}

/** Undefined inherits the context default; null explicitly disables a phase. */
export interface ActionOptions {
    readonly before?: UiCondition | null;
    readonly after?: AfterAction | null;
}

export interface ClickOptions extends ActionOptions {
    readonly repeat?: ClickRepeatOption;
}

export interface DragOptions extends ActionOptions {
    /** Time spent moving while holding the left button. Defaults to 300 ms. */
    readonly durationMs?: number;
}

/** Backends consume complete steps; the public SDK owns defaults and coordinate helpers. */
export type ReactionBackend = NativeContext;

/** A grid defined by the centers of its first and last cells. */
export interface UiGrid {
    /** Center of the first row and column. */
    readonly leftTop: ScreenPoint;
    /** Center of the last row and column; may be above or left of leftTop. */
    readonly rightBottom: ScreenPoint;
    /** Number of rows; its absolute value is used and zero means one. */
    readonly rowCount: number;
    /** Number of columns; its absolute value is used and zero means one. */
    readonly colCount: number;
}

type Execute = ReactionBackend["execute"];

const defaultTimeoutMs = 3_000;
const defaultPollIntervalMs = 50;

const i32Min = -2_147_483_648n;
const i32Max = 2_147_483_647n;

function integer(value: number, name: string): bigint {
    if (!Number.isSafeInteger(value)) {
        throw new Error(`${name} must be a safe integer`);
    }
    return BigInt(value);
}

function milliseconds(value: number, name: string, allowZero: boolean): number {
    if (!Number.isSafeInteger(value) || value < 0 || (!allowZero && value === 0)) {
        const range = allowZero ? "a non-negative safe integer" : "a positive safe integer";
        throw new Error(`${name} must be ${range}`);
    }
    return value;
}

function completeBefore(condition: UiCondition | null | undefined): UiCondition | null {
    if (condition == null) return null;
    if (condition.kind === "delay") {
        return {
            kind: "delay",
            durationMs: milliseconds(condition.durationMs, "before.durationMs", true),
        };
    }
    if (condition.kind !== "image") throw new Error("Unsupported prerequisite kind");
    if (typeof condition.template !== "string" || condition.template.trim().length === 0) {
        throw new Error("Image condition template cannot be empty");
    }
    if (condition.anchor != null && (!Number.isFinite(condition.anchor.x) || !Number.isFinite(condition.anchor.y)
        || condition.anchor.x < 0 || condition.anchor.x > 1 || condition.anchor.y < 0 || condition.anchor.y > 1)) {
        throw new Error("Image anchor coordinates must be between 0 and 1");
    }
    if (condition.search?.kind === "position") {
        const {x, y, unit, tolerance = 16} = condition.search.position;
        if (!Number.isFinite(x) || !Number.isFinite(y) || x < 0 || y < 0
            || (unit === "ratio" ? x > 1 || y > 1 : !Number.isInteger(x) || !Number.isInteger(y))) {
            throw new Error("Image position must use non-negative pixel coordinates or ratios between 0 and 1");
        }
        if (!Number.isSafeInteger(tolerance) || tolerance < 0 || tolerance > 1024) {
            throw new Error("Image position tolerance must be an integer between 0 and 1024");
        }
    }
    const threshold = condition.threshold ?? (condition.scaleInvariant ? 0.995 : 0.95);
    if (!Number.isFinite(threshold) || threshold < 0 || threshold > 1) {
        throw new Error("Image condition threshold must be between 0 and 1");
    }
    const timeoutMs = milliseconds(condition.timeoutMs ?? (condition.scaleInvariant ? 15_000 : defaultTimeoutMs), "timeoutMs", false);
    const pollIntervalMs = milliseconds(
        condition.pollIntervalMs ?? (condition.scaleInvariant ? 250 : defaultPollIntervalMs),
        "pollIntervalMs",
        false,
    );
    if (pollIntervalMs > timeoutMs) {
        throw new Error("pollIntervalMs cannot exceed timeoutMs");
    }
    return {kind: "image", target: structuredClone(condition.target ?? {mode: "fullScreen"}), template: condition.template, anchor: condition.anchor, search: structuredClone(condition.search), scaleInvariant: condition.scaleInvariant ?? false, threshold, timeoutMs, pollIntervalMs};
}

function completeAfter(action: AfterAction | null | undefined): AfterAction | null {
    if (action == null) return null;
    if (action.kind !== "delay") throw new Error("Unsupported attached action kind");
    return {
        kind: "delay",
        durationMs: milliseconds(action.durationMs, "after.durationMs", true),
    };
}

function copyPoint(point: ScreenPoint): ScreenPoint {
    const x = integer(point.x, "point.x");
    const y = integer(point.y, "point.y");
    if (x < i32Min || x > i32Max || y < i32Min || y > i32Max) {
        throw new Error("Point is outside the supported coordinate range");
    }
    return {x: point.x, y: point.y};
}

function count(value: number, name: string): bigint {
    const valueAsInteger = integer(value, name);
    const absolute = valueAsInteger < 0n ? -valueAsInteger : valueAsInteger;
    return absolute === 0n ? 1n : absolute;
}

function axisCoordinate(
    start: number,
    end: number,
    itemCount: number,
    index: number,
    axis: string,
): number {
    const startAsInteger = integer(start, `${axis} start`);
    const endAsInteger = integer(end, `${axis} end`);
    const normalizedCount = count(itemCount, `${axis} count`);
    const indexAsInteger = integer(index, `${axis} index`);
    const position = indexAsInteger > 0n ? indexAsInteger - 1n : indexAsInteger;
    const coordinate = startAsInteger === endAsInteger || normalizedCount === 1n
        ? startAsInteger
        : startAsInteger
            + (endAsInteger - startAsInteger) * position / (normalizedCount - 1n);
    if (coordinate < i32Min || coordinate > i32Max) {
        throw new Error(`Resolved ${axis} coordinate is outside the supported range`);
    }
    return Number(coordinate);
}

function arrayIndex(index: number, length: number): number {
    const indexAsInteger = integer(index, "array index");
    const lengthAsInteger = BigInt(length);
    const resolved = indexAsInteger > 0n
        ? indexAsInteger - 1n
        : indexAsInteger === 0n
            ? 0n
            : lengthAsInteger + indexAsInteger;
    if (resolved < 0n || resolved >= lengthAsInteger) {
        throw new Error(`click_in_array index ${index} is out of range`);
    }
    return Number(resolved);
}

export function createLocalMethods(execute: Execute) {
    let defaults: Pick<ActionStep, "before" | "after"> = {
        before: null,
        after: {kind: "delay", durationMs: 50},
    };

    function performAction(action: InputAction, message: string | null, options?: ActionOptions): void {
        const before = options?.before === undefined ? defaults.before : completeBefore(options.before);
        const after = options?.after === undefined ? defaults.after : completeAfter(options.after);
        execute(structuredClone({before, action, after, message}));
    }

    function performClick(
        point: ScreenPoint,
        message: string | null,
        options?: ClickOptions,
    ): void {
        performAction({kind: "click", point: copyPoint(point), repeat: options?.repeat ?? null}, message, options);
    }

    return Object.freeze({
        /** Updates subsequent operations in this context. Omitted phases keep their defaults. */
        set_defaults(options: ActionOptions): void {
            const before = options.before === undefined ? defaults.before : completeBefore(options.before);
            const after = options.after === undefined ? defaults.after : completeAfter(options.after);
            defaults = {before, after};
        },

        log(message: string, options?: ActionOptions): void {
            if (typeof message !== "string" || message.length > 2000) {
                throw new Error("log(message) must be a string of at most 2000 UTF-16 code units");
            }
            performAction({kind: "log", message}, null, options);
        },

        click(point: ScreenPoint, options?: ClickOptions): void {
            performClick(point, null, options);
        },

        drag(from: ScreenPoint, to: ScreenPoint, options?: DragOptions): void {
            const durationMs = milliseconds(options?.durationMs ?? 300, "drag.durationMs", true);
            performAction({kind: "drag", from: copyPoint(from), to: copyPoint(to), durationMs}, null, options);
        },

        click_in_grid(grid: UiGrid, row: number, col: number, options?: ClickOptions): void {
            const point = {
                x: axisCoordinate(
                    grid.leftTop.x,
                    grid.rightBottom.x,
                    grid.colCount,
                    col,
                    "grid x",
                ),
                y: axisCoordinate(
                    grid.leftTop.y,
                    grid.rightBottom.y,
                    grid.rowCount,
                    row,
                    "grid y",
                ),
            };
            performClick(
                point,
                `CLICK IN GRID AT (${row}, ${col}) RESOLVED TO (${point.x}, ${point.y})`,
                options,
            );
        },

        click_in_line(
            start: ScreenPoint,
            end: ScreenPoint,
            itemCount: number,
            index: number,
            options?: ClickOptions,
        ): void {
            const horizontal = start.y === end.y && start.x !== end.x;
            const vertical = start.x === end.x && start.y !== end.y;
            if (!horizontal && !vertical) {
                throw new Error(
                    "click_in_line requires distinct start and end points on one horizontal or vertical line",
                );
            }
            const point = horizontal
                ? {
                    x: axisCoordinate(start.x, end.x, itemCount, index, "line x"),
                    y: start.y,
                }
                : {
                    x: start.x,
                    y: axisCoordinate(start.y, end.y, itemCount, index, "line y"),
                };
            performClick(
                point,
                `CLICK IN LINE AT ${index} RESOLVED TO (${point.x}, ${point.y})`,
                options,
            );
        },

        click_in_array(
            points: readonly ScreenPoint[],
            index: number,
            options?: ClickOptions,
        ): void {
            if (points.length === 0) {
                throw new Error("click_in_array requires at least one point");
            }
            const resolvedIndex = arrayIndex(index, points.length);
            const source = points[resolvedIndex];
            const point = {x: source.x, y: source.y};
            performClick(
                point,
                `CLICK IN ARRAY AT ${index} RESOLVED TO (${point.x}, ${point.y})`,
                options,
            );
        },
    });
}

export type LocalContext = ReturnType<typeof createLocalMethods>;
export type NyraContext = Omit<NativeContext, "execute" | "log"> & LocalContext;

/** Creates isolated defaults for one macro invocation, regardless of the execution backend. */
export function createContext(backend: ReactionBackend): NyraContext {
    return Object.freeze({
        runId: backend.runId,
        delay(durationMs: number): void {
            backend.delay(milliseconds(durationMs, "durationMs", true));
        },
        ...createLocalMethods((step) => backend.execute(step)),
    });
}

export interface DebugMarker {
    readonly sequence: number;
    readonly step: ActionStep;
}

export interface DebugRenderer {
    /** Draw a numbered click, or a drag path, using the complete resolved step. */
    mark(marker: DebugMarker): void;
    log?(message: string): void;
    delay?(durationMs: number): void;
}

/** Preview backend: emits markers without sending input, capturing the screen or sleeping. */
export function createDebugContext(renderer: DebugRenderer, runId = "debug"): NyraContext {
    let sequence = 0;
    return createContext({
        runId,
        execute(step): void {
            if (step.action.kind === "log") {
                renderer.log?.(step.action.message);
            } else {
                renderer.mark({sequence: ++sequence, step});
            }
        },
        log(message): void {
            renderer.log?.(message);
        },
        delay(durationMs): void {
            renderer.delay?.(durationMs);
        },
    });
}
