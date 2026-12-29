import { defineNyra, defineStrategy, interval } from "./runtime/sdk";

let count = 0;
let total = 0;

const scout = defineStrategy({
    id: "scout",
    trigger: interval(10),
    color: "#33E078",
    onStart({storage}) {
        total = Number(storage.get("count") ?? 0);
    },
    tipText: () => `侦察 ${count} · 累计 ${total}`,
    reaction: {
        hotkey: "Ctrl+Alt+R",
        execute(ctx) {
            ctx.log(`第 ${total + 1} 次侦察`);
        },
    },
    onCompleted({storage}) {
        storage.set("count", total + 1);
        total += 1;
        count += 1;
    },
});

export default defineNyra({strategies: [scout]});
