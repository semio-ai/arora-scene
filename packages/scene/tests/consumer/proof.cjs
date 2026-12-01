const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || "playwright");

(async () => {
  const browser = await chromium.launch({
    headless: true,
    args: [
      "--use-gl=angle",
      "--use-angle=swiftshader",
      "--enable-unsafe-swiftshader",
    ],
  });
  try {
    const page = await browser.newPage({
      viewport: { width: 1100, height: 700 },
    });
    page.on("console", (message) =>
      console.log("BROWSER", message.type(), message.text()),
    );
    const browserErrors = [];
    page.on("pageerror", (error) => browserErrors.push(String(error)));
    page.on("requestfailed", (request) =>
      browserErrors.push(`${request.url()}: ${request.failure()?.errorText}`),
    );
    await page.addInitScript(() =>
      setInterval(() => {
        if (window.proof)
          console.log(
            "PROOF_STATE",
            JSON.stringify({
              writes: proof.writes,
              events: proof.events,
              ready: proof.ready,
              errors: proof.errors,
            }),
          );
      }, 5000),
    );
    await page.goto(process.env.SCENE_URL, {
      waitUntil: "networkidle",
      timeout: 60000,
    });
    await page
      .waitForFunction(
        () => window.proof?.ready?.drawn && window.proof.writes > 10,
        null,
        { timeout: 60000 },
      )
      .catch(async (error) => {
        console.error("STATE", await page.evaluate(() => window.proof));
        throw error;
      });
    console.log(
      "READY",
      await page.evaluate(() => ({
        writes: proof.writes,
        events: proof.events,
      })),
    );
    const hashes = new Set();
    const samples = [];
    const scenario = process.env.SCENE_SCENARIO || "all";
    assert(["all", "visual", "pointer"].includes(scenario));
    if (scenario !== "pointer") {
      for (let i = 0; i < 4; i++) {
        const before = await page.evaluate(() => ({
          writes: proof.writes,
          overlays: proof.overlays,
        }));
        await page.waitForFunction((n) => proof.writes > n + 7, before.writes, {
          timeout: 30000,
        });
        hashes.add(
          createHash("sha256")
            .update(await page.locator("canvas").screenshot())
            .digest("hex"),
        );
        samples.push(
          await page.evaluate(() => ({
            writes: proof.writes,
            overlays: proof.overlays,
          })),
        );
        console.log("SAMPLE", samples.at(-1));
      }
      console.log("CANVAS_SEQUENCE", {
        uniqueCanvasHashes: hashes.size,
        samples,
      });
      assert(
        hashes.size >= 3,
        "canvas keeps changing while every-frame writes continue",
      );
      assert(
        samples.at(-1).overlays > samples[0].overlays,
        "StrictMode keeps receiving overlay updates",
      );
    }
    if (scenario !== "visual") {
      // Find a handle from the overlay's own bounds, using real pointer moves.
      const box = await page.evaluate(
        () => proof.overlay.gizmos.find((g) => g.key === "goal").screen,
      );
      console.log("GOAL_BOX", box);
      const searchDeadline = Date.now() + 45000;
      let found;
      // Search the visible part only, so an offscreen handle cannot prolong the test.
      for (
        let y = Math.max(1, box.min_y);
        y <= Math.min(699, box.max_y) && !found && Date.now() < searchDeadline;
        y += 8
      ) {
        for (
          let x = Math.max(1, box.min_x);
          x <= Math.min(1099, box.max_x) && Date.now() < searchDeadline;
          x += 8
        ) {
          await page.mouse.move(x, y);
          await page.waitForTimeout(70);
          if (
            await page.evaluate(() => proof.overlay.pointer?.key === "goal")
          ) {
            found = { x, y };
            break;
          }
        }
      }
      assert(found, "goal handle can be hovered");
      await page.mouse.down();
      await page.mouse.move(found.x + 30, found.y + 15, { steps: 8 });
      await page.mouse.up();
      await page.waitForFunction(() => proof.events.control > 0);
      await page.evaluate(() =>
        scene.control({ op: "configure", key: "goal", interactive: false }),
      );
      // Pick on the robot rather than the empty background (which has no instance).
      const element = await page.evaluate(
        () =>
          proof.overlay.elements
            .filter((e) => e.instance === "robot")
            .sort(
              (a, b) =>
                (b.max_x - b.min_x) * (b.max_y - b.min_y) -
                (a.max_x - a.min_x) * (a.max_y - a.min_y),
            )[0],
      );
      assert(element, "robot has a visible pick target");
      await page.mouse.move(element.x, element.y);
      await page.waitForTimeout(700);
      await page.mouse.down();
      await page.waitForTimeout(700);
      await page.mouse.up();
      await page.waitForFunction(() => proof.events.pick > 0);
    }
    const result = await page.evaluate(() => ({
      events: proof.events,
      writes: proof.writes,
      ready: proof.ready,
      errors: proof.errors,
    }));
    assert.deepEqual(result.errors, []);
    assert.deepEqual(browserErrors, []);
    console.log(
      JSON.stringify(
        { samples, uniqueCanvasHashes: hashes.size, result },
        null,
        2,
      ),
    );
  } finally {
    await browser.close();
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
