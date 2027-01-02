import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const origin = new URL(process.argv[2] ?? "http://127.0.0.1:8080").origin;
const chrome = process.env.CHROME ??
    (process.platform === "darwin"
        ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
        : "chromium");
const output = process.env.GPUI_BROWSER_OUTPUT ??
    path.join(path.dirname(fileURLToPath(import.meta.url)), "target", "pointer-test", String(Date.now()));
fs.mkdirSync(output, { recursive: true });
const log = fs.openSync(path.join(output, "chrome.log"), "w");
const browser = spawn(chrome, [
    "--headless=new", "--no-first-run", "--no-default-browser-check",
    "--use-gl=angle", "--use-angle=swiftshader", "--enable-unsafe-swiftshader",
    "--remote-debugging-port=0", `--user-data-dir=${path.join(output, "profile")}`,
    "about:blank",
], { stdio: ["ignore", log, log] });
const delay = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));
let launchError;
browser.on("error", error => { launchError = error; });
let socket;
try {
    let port;
    for (let attempt = 0; attempt < 100; attempt++) {
        if (launchError) throw launchError;
        if (browser.exitCode !== null) throw new Error(`Chrome exited; see ${output}/chrome.log`);
        const portFile = path.join(output, "profile", "DevToolsActivePort");
        if (fs.existsSync(portFile)) {
            port = fs.readFileSync(portFile, "utf8").split("\n")[0];
            break;
        }
        await delay(100);
    }
    assert.ok(port, "Chrome did not start");
    const pages = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    socket = new WebSocket(pages.find(page => page.type === "page").webSocketDebuggerUrl);
    await new Promise((resolve, reject) => {
        socket.addEventListener("open", resolve, { once: true });
        socket.addEventListener("error", reject, { once: true });
    });
    let nextId = 0;
    const pending = new Map();
    const errors = [];
    socket.addEventListener("message", ({ data }) => {
        const message = JSON.parse(data);
        if (message.id) {
            const request = pending.get(message.id);
            if (!request) return;
            pending.delete(message.id);
            clearTimeout(request.timer);
            if (message.error) request.reject(new Error(JSON.stringify(message.error)));
            else request.resolve(message.result);
        } else if (message.method === "Runtime.exceptionThrown") {
            errors.push(message.params);
            for (const request of pending.values()) {
                clearTimeout(request.timer);
                request.reject(new Error(JSON.stringify(message.params.exceptionDetails)));
            }
            pending.clear();
        }
    });
    const call = (method, params = {}) => new Promise((resolve, reject) => {
        const id = ++nextId;
        // This deadline is outside the page so a main-thread trap or hang cannot hide.
        const timer = setTimeout(() => {
            pending.delete(id);
            reject(new Error(`Timed out: ${method}; see ${output}/chrome.log`));
        }, 120_000);
        timer.unref();
        pending.set(id, { resolve, reject, timer });
        socket.send(JSON.stringify({ id, method, params }));
    });
    await call("Runtime.enable");
    await call("Page.enable");
    await call("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: false });
    const loaded = new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("Page did not load")), 10_000);
        socket.addEventListener("message", function onLoad({ data }) {
            if (JSON.parse(data).method === "Page.loadEventFired") {
                clearTimeout(timer);
                socket.removeEventListener("message", onLoad);
                resolve();
            }
        });
    });
    await call("Page.navigate", { url: origin });
    await loaded;
    const result = await call("Runtime.evaluate", {
        awaitPromise: true, returnByValue: true,
        expression: `(async () => {
            document.body.replaceChildren();
            document.body.style.margin = "0";
            const module = await import("/pointer-test.js");
            await module.default();
            const fixture = await module.open_pointer_fixture();
            const canvas = document.querySelector("canvas");
            if (!canvas) throw new Error("Window did not create a canvas");
            const rect = canvas.getBoundingClientRect();
            const x = Math.round(rect.left + rect.width / 2) + 0.25;
            const y = Math.round(rect.top + rect.height / 2) + 0.5;

            function send(type, phase, x, y, prediction) {
                const event = new PointerEvent(type, {
                    pointerType: "touch", pointerId: 1, clientX: x, clientY: y,
                    isPrimary: true, bubbles: true, cancelable: true,
                });
                if (prediction) {
                    const next = new PointerEvent("pointermove", {
                        clientX: x + 0.75, clientY: y + 2.25,
                    });
                    Object.defineProperty(next, "timeStamp", { value: event.timeStamp + 20 });
                    Object.defineProperty(event, "getPredictedEvents", { value: () => [next] });
                }
                canvas.dispatchEvent(event);
                return {
                    phase, expected: [event.offsetX, event.offsetY],
                    prediction, actual: Array.from(fixture.drain()),
                };
            }

            const samples = [];
            for (const step of [0.5, -0.5, 1, -1, 3.5, -3.5]) {
                samples.push(send("pointerdown", 0, x, y, false));
                for (let move = 1; move <= 8; move++) {
                    samples.push(send("pointermove", 1, x, y + move * step, true));
                }
                const cancel = step < 0;
                samples.push(send(cancel ? "pointercancel" : "pointerup",
                    cancel ? 3 : 2, x, y + 8 * step, false));
            }
            fixture.free();
            return samples;
        })()`,
    });
    assert.equal(result.exceptionDetails, undefined, JSON.stringify(result.exceptionDetails));
    const samples = result.result.value;
    assert.equal(samples.length, 60);
    assert.ok(samples.some(({ expected }) => expected.some(value => !Number.isInteger(value))));
    for (const { phase, expected: [x, y], prediction, actual } of samples) {
        assert.equal(actual.length, 5, "One translated touch event per DOM event");
        assert.equal(actual[0], phase);
        assert.deepEqual(actual.slice(1, 3), [x, y], "Raw position must retain CSS fractions");
        assert.deepEqual(actual.slice(3), prediction ? [x + 0.375, y + 1.125] : [null, null],
            "Predict from fractional client displacement and cap to 10 ms");
    }
    assert.deepEqual(errors, []);
    console.log("60 browser touch events retain fractional positions and capped predictions");
} finally {
    socket?.close();
    browser.kill();
    fs.closeSync(log);
}
