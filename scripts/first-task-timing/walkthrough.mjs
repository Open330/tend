// Run by run.sh with a private loopback dashboard and a new browser profile.
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { join } from "node:path";
import process from "node:process";
import { setTimeout } from "node:timers/promises";

const [revision, variant, output] = process.argv.slice(2);
const { TIMING_URL: base, TIMING_TOKEN: token, TIMING_ROOT: root } = process.env;
if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(base) || !/^[a-f0-9]{48}$/.test(token) || !root) {
  throw new Error("A private timing fixture is required");
}

const { chromium } = createRequire(import.meta.url)(process.env.TEND_PLAYWRIGHT_PACKAGE);
const browser = await chromium.launch();
const page = await browser.newPage({ locale: "en-US", viewport: { width: 1440, height: 900 } });
page.setDefaultTimeout(30_000);
const started = process.hrtime.bigint();
try {
  const observed = new Map();
  const firstRequests = new Map();
  const operationFor = (request) => {
    const path = new URL(request.url()).pathname;
    return ["task-options", "task-preview", "task-start", "up"]
      .find((operation) => path === "/api/work-control/" + operation);
  };
  page.on("request", (request) => {
    const operation = operationFor(request);
    if (!operation || firstRequests.has(operation)) return;
    firstRequests.set(operation, request);
    observed.set(operation + "_sent_ms", process.hrtime.bigint());
  });
  page.on("response", (response) => {
    const request = response.request();
    const operation = operationFor(request);
    if (!operation || firstRequests.get(operation) !== request) return;
    observed.set(operation + "_headers_ms", process.hrtime.bigint());
  });
  await page.goto(`${base}/home#token=${token}`);
  await page.locator("#start-work").click();
  const legacy = await page.locator("#start-work-id").isVisible();
  if (legacy) await page.locator("#start-work-id").fill("first-task-fixture");
  await page.locator("#start-body").fill("Write a greeting in greeting.txt");
  const endpoint = legacy ? "/api/work-control/up" : "/api/work-control/task-start";
  const response = page.waitForResponse(
    (res) => res.request().method() === "POST" && new URL(res.url()).pathname === endpoint,
  );
  await page.locator("#start-submit").click();
  const launch = await response;
  const launchResponded = process.hrtime.bigint();
  if (!launch.ok()) throw new Error(`Task launch returned HTTP ${launch.status()}`);
  if (!legacy) {
    const receipt = await launch.json();
    if (receipt.state !== "started") throw new Error(receipt.detail || `Task launch state: ${receipt.state}`);
  }
  await page.locator("#start-dialog").waitFor({ state: "hidden" });

  const result = page.locator("#lanes").getByText("Timing fixture greeting is ready", { exact: true });
  // Polling cadence is part of the product experience. Wait for Home itself
  // to show the result, through its normal refresh path.
  await result.first().waitFor({ timeout: 90_000 });
  const visible = process.hrtime.bigint();
  const greeting = await readFile(join(root, "project", "greeting.txt"), "utf8");
  if (greeting !== "Hello from Tend.\n") throw new Error("The fixture task did not write the greeting");
  let received;
  for (let i = 0; i < 20 && received === undefined; i++) {
    const content = await readFile(join(root, "prompt-ns"), "utf8").catch((error) => {
      if (error.code !== "ENOENT") throw error;
      return "";
    });
    if (/^\d+$/.test(content)) received = BigInt(content);
    else await setTimeout(50);
  }
  if (received === undefined || received < started || received > visible) {
    throw new Error("Fixture did not receive the prompt before the result");
  }
  const ms = (ns) => Math.round(Number(ns - started) / 1e6);
  const sample = {
    revision,
    variant,
    flow: legacy ? "explicit-id" : "task-defaults",
    first_prompt_ms: ms(received),
    launch_response_ms: ms(launchResponded),
    browser_milestones: Object.fromEntries([...observed].map(([key, ns]) => [key, ms(ns)])),
    first_result_ms: ms(visible),
  };
  await writeFile(output, `${JSON.stringify(sample)}\n`);
  console.log(sample);
} catch (error) {
  // A Playwright navigation error may include the bootstrap URL.
  console.error(String(error).replaceAll(token, "<token>"));
  process.exitCode = 1;
} finally {
  await browser.close();
}
