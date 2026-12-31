#!/usr/bin/env node
// Browser end-to-end test of the dashboard's Home (/home) against a scratch
// tendd: answer a question, decide a result, and see both land in Recent activity;
// then the same on a phone-sized viewport. On the desktop it also types to a
// pane in Explore and reads the answered question in Explore → Messages,
// including the retired workbench's `#message=` link that now opens there.
//
//   apps/tend-ios/Scripts/scratch-tendd.sh up        # seeds a question + a result
//   apps/tend-ios/Scripts/scratch-tendd.sh seed      # one more pair for the phone run
// The desktop run uses status emphasis (cards answer in place), the phone
// run the compact list (a decision opens in the details sheet).
//   TEND_HOME_URL=http://127.0.0.1:7979 \
//   TEND_HOME_TOKEN=$(apps/tend-ios/Scripts/scratch-tendd.sh token) \
//   node scripts/dashboard-home-e2e.mjs
//
// Never point it at a daemon whose items are real: it answers and decides.
// Playwright: TEND_PLAYWRIGHT_PACKAGE (default `playwright-core`), with the
// installed Chrome (`channel: chrome`) unless TEND_TEST_CHROMIUM names a
// browser executable. One browser, closed at the end.

const base = process.env.TEND_HOME_URL || "http://127.0.0.1:7979";
const token = process.env.TEND_HOME_TOKEN;
if (!token) {
  console.error("TEND_HOME_TOKEN is required (the scratch daemon's operator token)");
  process.exit(2);
}
const pkg = process.env.TEND_PLAYWRIGHT_PACKAGE || "playwright-core";
const { chromium } = await import(pkg);
const launch = process.env.TEND_TEST_CHROMIUM
  ? { executablePath: process.env.TEND_TEST_CHROMIUM }
  : { channel: "chrome" };
const browser = await chromium.launch({ headless: true, ...launch });

function check(condition, message) {
  if (!condition) throw new Error(message);
}

async function run(name, contextOptions) {
  // The board's lanes, not the default "waiting first" list.
  const { layout = "emphasis", ...options } = contextOptions;
  const context = await browser.newContext(options);
  if (layout) await context.addInitScript((value) => localStorage.setItem("tend.home.cardLayout", value), layout);
  const page = await context.newPage();
  const problems = [];
  page.on("pageerror", (error) => problems.push(`pageerror: ${error.message}`));
  page.on("console", (message) => {
    // A CSP refusal shows up here: Home must run under its strict policy.
    if (message.type() === "error") problems.push(`console: ${message.text()}`);
  });
  // The token arrives in the fragment, the way a link from `tend` brings it.
  await page.goto(`${base}/home#token=${token}`);
  check(!page.url().includes(token), "the token stayed in the address bar");
  const yourTurn = page.locator(".lane.needsYou");
  const finished = page.locator(".lane.finished");
  const phone = (contextOptions.viewport?.width || 1440) < 760;
  await yourTurn.locator(".card.decision, .row-c").first().waitFor({ timeout: 15000 });

  // In the compact list a decision opens beside the board; with status
  // emphasis (the default) the card answers in place.
  const compact = contextOptions.layout === "compact";
  const decisionNamed = async (kind) => {
    if (!compact) {
      const card = yourTurn.locator(".card.decision", { has: page.locator(".kind", { hasText: kind }) }).first();
      return { card, id: await card.getAttribute("data-id") };
    }
    const rows = yourTurn.locator(".row-c");
    for (let i = 0; i < (await rows.count()); i += 1) {
      await rows.nth(i).click();
      const card = page.locator("#inspector .card.decision");
      if (await card.locator(".kind", { hasText: kind }).count()) return { card, id: await rows.nth(i).getAttribute("data-id") };
      // On a phone the details cover the list: close them first.
      await page.keyboard.press("Escape");
      await page.locator("#inspector").waitFor({ state: "hidden", timeout: 5000 });
    }
    throw new Error(`no ${kind} in Your turn`);
  };
  const gone = (id) => yourTurn.locator(`[data-id="${id}"]`).waitFor({ state: "detached", timeout: 15000 });

  // Answer the first question.
  const { card: question, id: questionId } = await decisionNamed("Question");
  const title = (await question.locator(".d-title, .e-title").first().textContent()).trim();
  await question.getByRole("button", { name: /Answer…|Other…/ }).click();
  const answer = `e2e answer ${Date.now()}`;
  await question.locator("textarea").fill(answer);
  await question.getByRole("button", { name: "Send" }).click();
  await gone(questionId);

  // Decide the first result: pick an option, then Accept.
  const { card: review, id: reviewId } = await decisionNamed("Review");
  const reviewTitle = (await review.locator(".d-title, .e-title").first().textContent()).trim();
  const option = review.locator(".option").first();
  if (await option.count()) {
    await option.click();
    await review.locator("textarea").fill("e2e: accepted with its first option");
    await review.locator(".composer").getByRole("button", { name: "Accept result" }).click();
  } else {
    await review.getByRole("button", { name: "Accept result" }).click();
  }
  await gone(reviewId);

  // Both show up in Recent activity with what was decided.
  if (phone) await page.getByRole("tab", { name: /Recent activity/ }).click();
  const answered = finished.locator(`[data-id="human_answer:${questionId}"]`);
  await answered.waitFor({ timeout: 15000 });
  if (!compact) check((await answered.textContent()).includes(answer), "Recent activity does not show the answer that was sent");
  await finished.locator(`[data-id="review:${reviewId}"]`).waitFor({ timeout: 15000 });
  if (phone) check(!(await yourTurn.isVisible()), "the phone shows one lane at a time");

  // Review and Mark reviewed, where the daemon serves its board (GET /api/home).
  const reviewButton = page.locator("#review-button");
  if (!compact && (await reviewButton.isVisible())) {
    await reviewButton.click();
    const rows = page.locator("#review-list .review-row");
    const before = await rows.count();
    if (before) {
      const title = (await rows.first().locator(".e-title").textContent()).trim();
      await rows.first().getByRole("button", { name: "Mark reviewed" }).click();
      // Home's CSP refuses page-side evaluation, so poll from here.
      for (let tries = 0; (await rows.count()) >= before; tries += 1) {
        check(tries < 60, "the reviewed unit stayed in Review");
        await page.waitForTimeout(250);
      }
      await page.locator("#review-done").click();
      await finished.getByRole("button", { name: /Show \d+ reviewed/ }).waitFor({ timeout: 15000 });
      console.log(`  looks good: "${title}" left Review and folded into "Show N reviewed"`);
    } else {
      await page.locator("#review-done").click();
    }
  }

  // A unit opens the inspector and Escape closes it.
  const unit = page.locator(".lane:visible .card.work, .lane:visible .row-c").first();
  if (await unit.count()) {
    await unit.click();
    await page.locator("#inspector .nowbox").waitFor({ timeout: 5000 });
    await page.keyboard.press("Escape");
    await page.locator("#inspector").waitFor({ state: "hidden", timeout: 5000 });
  }
  // Explore: open a shell pane in the shell and type to it. The scratch
  // daemon's holder pane runs `cat`, which prints back what it is sent.
  if (!compact) {
    await page.goto(`${base}/explore`);
    await page.locator(".ex-row").first().waitFor({ timeout: 15000 });
    const shell = page.locator(".ex-row", { has: page.locator(".ex-sub", { hasText: /^cat$/ }) }).first();
    if (await shell.count()) {
      await shell.click();
      const marker = `e2e-explore-${Date.now()}`;
      await page.locator(".ex-composer textarea").fill(marker);
      await page.keyboard.press("Enter");
      await page.locator(".ex-output", { hasText: marker }).waitFor({ timeout: 15000 });
      console.log("  explore: typed to a pane and saw it in its live output");
    } else {
      console.log("  explore: no shell pane running cat to type to; skipped");
    }
    // Explore → Messages: the collaboration reader. The seeded question
    // went to the console as a request, so it is listed, and an operator
    // reads its body.
    await page.goto(`${base}/explore/messages`);
    const message = page.locator(".mx-row").first();
    await message.waitFor({ timeout: 15000 });
    const id = await message.getAttribute("data-id");
    await message.click();
    await page.locator(".mx-detail .mx-message pre").first().waitFor({ timeout: 5000 });
    check(new URL(page.url()).hash.includes(`open=${encodeURIComponent(id)}`), "the open message is not in the address");
    await page.getByRole("tab", { name: "Graph" }).click();
    await page.locator(".mx-graph .mx-edge-group").first().waitFor({ timeout: 5000 });
    await page.getByRole("tab", { name: "Sequence" }).click();
    await page.locator(".mx-seq .mx-event").first().waitFor({ timeout: 5000 });
    // The retired workbench's message link opens here, with or without a
    // pane beside it (the shell's link adapter, legacy-link.mjs).
    for (const extra of ["", "&pane=%25999"]) {
      await page.goto(`${base}/workbench#message=${encodeURIComponent(id)}${extra}`);
      await page.waitForURL((url) => url.pathname === "/explore/messages" && url.hash.includes("message="), { timeout: 15000 });
      await page.locator(`.mx-row[data-id="${id}"]`).waitFor({ timeout: 15000 });
    }
    // Anything else at the old address goes Home.
    await page.goto(`${base}/workbench#tab=timeline`);
    await page.waitForURL((url) => url.pathname === "/home", { timeout: 15000 });
    console.log(`  messages: read ${id}, drew its graph and sequence; the old /workbench links opened it here`);
  }
  check(!problems.length, problems.join("\n"));
  await context.close();
  console.log(`ok ${name}: answered "${title}", accepted "${reviewTitle}"`);
}

let failed = false;
try {
  await run("desktop, status emphasis", { viewport: { width: 1440, height: 900 } });
  await run("phone, compact list", { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true, colorScheme: "dark", layout: "compact" });
} catch (error) {
  failed = true;
  console.error(`not ok: ${error.message}`);
} finally {
  await browser.close();
}
process.exit(failed ? 1 : 0);
