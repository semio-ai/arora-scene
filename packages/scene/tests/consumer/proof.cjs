const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');

(async () => {
  const browser = await chromium.launch({headless:true, args:['--use-gl=angle','--use-angle=swiftshader','--enable-unsafe-swiftshader']});
  try {
    const page = await browser.newPage({viewport:{width:1100,height:700}});
    page.on('console', message => console.log('BROWSER', message.type(), message.text()));
    page.on('pageerror', error => console.error('PAGEERROR', error));
    await page.goto(process.env.SCENE_URL, {waitUntil:'networkidle', timeout:90000});
    await page.waitForFunction(() => window.proof?.ready?.drawn && window.proof.writes > 10, null, {timeout:180000});
    console.log('READY', await page.evaluate(() => ({writes:proof.writes, events:proof.events})));
    const hashes = new Set();
    const samples = [];
    for (let i = 0; i < 4; i++) {
      const before = await page.evaluate(() => ({writes:proof.writes, overlays:proof.overlays}));
      await page.waitForFunction(n => proof.writes > n + 7, before.writes, {timeout:30000});
      hashes.add(createHash('sha256').update(await page.locator('canvas').screenshot()).digest('hex'));
      samples.push(await page.evaluate(() => ({writes:proof.writes, overlays:proof.overlays})));
      console.log('SAMPLE', samples.at(-1));
    }
    assert(hashes.size >= 3, 'canvas keeps changing while every-frame writes continue');
    assert(samples.at(-1).overlays > samples[0].overlays, 'StrictMode keeps receiving overlay updates');
    // Find a handle from the overlay's own bounds, using real pointer moves.
    const box = await page.evaluate(() => proof.overlay.gizmos.find(g => g.key === 'goal').screen);
    console.log('GOAL_BOX', box);
    let found;
    for (let y = box.min_y; y <= box.max_y && !found; y += 8) {
      for (let x = box.min_x; x <= box.max_x; x += 8) {
        await page.mouse.move(x,y);
        await page.waitForTimeout(70);
        if (await page.evaluate(() => proof.overlay.pointer?.key === 'goal')) { found = {x,y}; break; }
      }
    }
    assert(found, 'goal handle can be hovered');
    await page.mouse.down();
    await page.mouse.move(found.x + 30, found.y + 15, {steps:8});
    await page.mouse.up();
    await page.waitForFunction(() => proof.events.control > 0);
    await page.mouse.click(20,20);
    await page.waitForFunction(() => proof.events.pick > 0);
    const result = await page.evaluate(() => ({events:proof.events,writes:proof.writes,ready:proof.ready,errors:proof.errors}));
    assert.deepEqual(result.errors, []);
    console.log(JSON.stringify({samples,uniqueCanvasHashes:hashes.size,result}, null, 2));
  } finally { await browser.close(); }
})().catch(error => {console.error(error);process.exitCode=1;});
