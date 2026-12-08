// Lose every reply to one decision (three or more in a row), then close and
// restart Chromium with the same profile, like reopening the phone browser.
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createRequire } from "node:module";
const { chromium } = createRequire(import.meta.url)(process.env.TEND_PLAYWRIGHT_PACKAGE || "playwright");
const profile = await mkdtemp(join(tmpdir(), "tend-phone-"));
const { TEND_SERVER: url, TEND_TOKEN: token } = process.env;
const launch = () => chromium.launchPersistentContext(profile, {
  executablePath: process.env.TEND_TEST_CHROMIUM,
  viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, headless: true,
});
const phases = {};
let browser;
try {
  browser = await launch();
  let page = browser.pages()[0];
  const start = performance.now();
  await page.goto(url + "/home#token=" + token);
  const card = page.locator(".lane.needsYou .card.decision").filter({ hasText: "Publish the remote decision fixture?" });
  await card.waitFor({ state: "visible" });
  assert.match(await card.innerText(), /build/i);
  const found = performance.now();
  phases.find = (found - start) / 1000;
  await card.getByRole("button", { name: "Accept result" }).click();
  // The page retries under the same key; the fixture drops every reply
  // until at least three are lost in a row.
  const status = async () => (await (await fetch(url + "/__fixture/status")).json()).drops;
  for (const limit = performance.now() + 15000; (await status()) < 3;) {
    assert.ok(performance.now() < limit, "fewer than three replies lost in a row");
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  const dropped = performance.now();
  phases.decide_and_drop = (dropped - found) / 1000;
  await browser.close();
  assert.ok((await fetch(url + "/__fixture/reopen", { method: "POST" })).ok);
  browser = await launch();
  page = browser.pages()[0];
  await page.goto(url + "/home");
  const notice = page.locator(".kept-notice.ok").filter({ hasText: "Publish the remote decision fixture?" });
  await notice.waitFor({ state: "visible", timeout: 15000 });
  assert.match(await notice.innerText(), /Recorded earlier/);
  assert.equal(await notice.count(), 1);
  const end = performance.now();
  phases.relaunch_and_receipt = (end - dropped) / 1000;
  assert.ok((await fetch(url + "/__fixture/timings", { method: "POST", body: JSON.stringify(phases) })).ok);
  assert.ok(end - start < 60000, JSON.stringify(phases));
} finally {
  await browser?.close();
  await rm(profile, { recursive: true, force: true });
}
