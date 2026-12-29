import { defineNyra, defineStrategy, interval } from "./runtime/sdk";

let count = 0;

const scout = defineStrategy({
    id: "scout",
    trigger: interval(10),
    color: "#33E078",
    tipText: ({storage}) => `侦察 ${count} · 累计 ${storage.get("count") ?? 0}`,
    reaction: {
        hotkey: "Ctrl+Alt+R",
        execute(ctx) {
            const total = Number(ctx.storage.get("count") ?? 0) + 1;
            ctx.storage.set("count", total);
            count += 1;
            ctx.log(`已记录第 ${total} 次侦察`);
        },
    },
});

export default defineNyra({strategies: [scout]});
