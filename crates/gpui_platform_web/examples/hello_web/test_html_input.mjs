// Run against `trunk serve` with Playwright installed.
import assert from "node:assert/strict";
import { chromium } from "playwright";

const origin = process.argv[2] ?? "http://127.0.0.1:8080";
const browser = await chromium.launch({
    executablePath: process.env.CHROME,
    args: ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader"],
});

async function checkCompositing(backend) {
    const page = await browser.newPage({ viewport: { width: 720, height: 460 } });
    await page.goto(new URL(`/?backend=${backend}`, origin).href);
    await page.evaluate(async () => {
        document.body.replaceChildren();
        document.body.style.background = "white";
        if (window.GPUDevice) {
            const create = GPUDevice.prototype.createRenderPipeline;
            window.pipelineCreations = 0;
            GPUDevice.prototype.createRenderPipeline = function(descriptor) {
                window.pipelineCreations++;
                return create.call(this, descriptor);
            };
        }
        const test = await import("/native-view-test.js");
        await test.default();
    });
    const backdrop = page.locator("#backdrop");
    await backdrop.waitFor({ state: "attached" });
    const initialPipelines = await page.evaluate(() => window.pipelineCreations);
    const alphaMode = () => page.evaluate(() =>
        document.querySelector("canvas").getContext("webgpu").getConfiguration().alphaMode);
    const label = () => page.screenshot({ clip: { x: 24, y: 86, width: 110, height: 32 } });
    const before = await label();
    await page.mouse.click(60, 24);
    await backdrop.waitFor();
    assert.ok(before.equals(await label()), "Showing a native view must not change text on an opaque overlay");
    await page.mouse.click(60, 24);
    await backdrop.waitFor({ state: "hidden" });
    if (backend === "webgpu") {
        assert.equal(await alphaMode(), "opaque", "hidden views don't require transparency");
        await page.mouse.click(200, 24);
        await backdrop.waitFor({ state: "detached" });
        await page.mouse.click(375, 24);
        await page.waitForFunction(() =>
            document.querySelector("canvas").getContext("webgpu").getConfiguration().alphaMode === "premultiplied");
        assert.equal(await page.evaluate(() => window.pipelineCreations), initialPipelines,
            "switching canvas alpha modes should reuse render pipelines");
    }
    await page.close();
}

try {
    for (const backend of ["webgpu", "webgl"]) {
        await checkCompositing(backend);
        const page = await browser.newPage({ viewport: { width: 720, height: 460 } });
        await page.goto(new URL(`/html-input?backend=${backend}`, origin).href);
        const field = page.locator('[contenteditable="plaintext-only"]');
        await field.waitFor();
        const { x, y, width } = await field.boundingBox();
        await field.evaluate(element => {
            element.addEventListener("keydown", event => {
                if (event.ctrlKey && event.key === "Enter") element.dataset.leaked = "true";
            });
        });
        await page.mouse.click(x + 50, y + 50);
        await page.keyboard.type("hello");
        assert.equal(await field.textContent(), "hello");
        await page.keyboard.press("Control+Enter");
        assert.equal(await field.getAttribute("data-leaked"), null);
        assert.equal(await field.textContent(), "", "GPUI reserved shortcut");
        await page.keyboard.type("again");
        assert.equal(await field.textContent(), "again");
        await page.mouse.click(x + width - 50, y + 32);
        assert.equal(await field.textContent(), "", "GPUI button over HTML");
        await page.keyboard.type("restored");
        assert.equal(await field.textContent(), "restored", "focus returned to HTML");
        await page.keyboard.press("Shift+ArrowLeft");
        assert.equal(await page.evaluate(() => window.getSelection().toString()), "d");
        await page.mouse.click(40, 32);
        assert.equal(await field.evaluate(element => element === document.activeElement), false);

        // The button moved. Its old location should now reach the HTML field.
        await page.setViewportSize({ width: 960, height: 460 });
        await page.waitForFunction(
            oldWidth => document.querySelector('[contenteditable="plaintext-only"]').offsetWidth > oldWidth,
            width,
        );
        await page.mouse.click(x + width - 50, y + 32);
        await page.keyboard.type("!");
        assert.match(await field.textContent(), /!/);
        const resized = await field.boundingBox();
        await page.mouse.click(resized.x + resized.width - 50, resized.y + 32);
        assert.equal(await field.textContent(), "", "resized GPUI overlay");

        if (backend === "webgl") {
            // Exercise automatic fallback without adding backend selection to the example.
            await page.addInitScript(() => Object.defineProperty(navigator, "gpu", { value: undefined }));
        }
        await page.goto(new URL("/html-video", origin).href);
        const video = page.locator("video");
        await video.waitFor();
        const context = backend === "webgl" ? "webgl2" : "webgpu";
        assert.ok(await page.locator("canvas").evaluate((canvas, type) => !!canvas.getContext(type), context));
        assert.match(await video.getAttribute("src"), /\/cc0-videos\/flower\.mp4$/);
        assert.equal(await video.getAttribute("crossorigin"), "anonymous");
        const bounds = await video.boundingBox();
        // Exercise the overlay without depending on the external media host.
        await video.evaluate(element => {
            Object.defineProperty(element, "paused", { value: true, writable: true });
            element.play = async () => { element.paused = false; };
            element.pause = () => { element.paused = true; };
        });
        const controlsY = bounds.y + bounds.height - 34;
        await page.mouse.click(bounds.x + 45, controlsY);
        assert.equal(await video.evaluate(element => element.paused), false);
        await page.mouse.click(bounds.x + 45, controlsY);
        assert.equal(await video.evaluate(element => element.paused), true);
        await page.mouse.wheel(0, 140);
        await page.waitForFunction(
            top => document.querySelector("video").getBoundingClientRect().top < top,
            bounds.y,
            { timeout: 3000 },
        );
        await page.close();
        console.log(`PASS: HTML input (${backend})`);
    }
} finally {
    await browser.close();
}
