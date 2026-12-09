// SPDX-License-Identifier: Apache-2.0
import { chromium } from "playwright";
import { basename, join } from "node:path";
import { pages, plaintextPages, reviews } from "./captures.mjs";
import { credentials, pierContract, proxy, seed, server, tls } from "./fixtures.mjs";

const interim = process.env.SMOKE_INTERIM === "1";
const failures = [];
const desktop = { width: 1440, height: 900 };
const phone = { width: 390, height: 844 };
const browser = await chromium.launch({ executablePath: process.env.SMOKE_CHROMIUM });

function pending(name, unit) {
  if (!interim || !unit) return false;
  console.log(`PENDING ${unit} ${name}`);
  return true;
}

async function visit(page, url, browserErrors) {
  browserErrors.length = 0;
  const response = await page.goto(url, { waitUntil: "load", timeout: 30_000 });
  if (!response || response.status() !== 200) throw new Error(`HTTP ${response?.status() ?? "unavailable"}`);
  const { pathname } = new URL(url);
  if (new URL(page.url()).pathname !== pathname) throw new Error("unexpected redirect");
  await requireSafePage(page, browserErrors);
}

async function requireSafePage(page, browserErrors) {
  const { pathname } = new URL(page.url());
  if ((pathname === "/admin/matrix" || pathname.startsWith("/admin/matrix/")) &&
      await page.locator('[data-state="not-configured"]').count()) {
    throw new Error("Matrix reads are not configured for the fixture");
  }
  if (/<script[\s>]/i.test(await page.content())) throw new Error("page contains a script element");
  if (browserErrors.length) throw new Error(`${browserErrors.length} browser console or page error(s)`);
  if (await page.locator("h1").count() !== 1) throw new Error("expected one page heading");
  const body = await page.locator("body").innerText();
  const values = await page.locator("input:not([type=hidden]), textarea").evaluateAll(
    (fields) => fields.map((field) => field.value).join("\n"),
  );
  if (credentials.some((value) => value && (body.includes(value) || values.includes(value)))) {
    throw new Error("a disposable credential would be visible in the screenshot");
  }
  if (/eyJ[\w-]{12,}\.eyJ[\w-]{12,}\.[\w-]{16,}/.test(`${body}\n${values}`)) {
    throw new Error("a token would be visible in the screenshot");
  }
}

async function capture(page, name, suffix, browserErrors) {
  await page.evaluate(() => document.fonts.ready);
  await requireSafePage(page, browserErrors);
  const filename = `${name}-${suffix}.png`;
  await page.screenshot({ path: join("/screenshots", filename), animations: "disabled" });
  console.log(`PASS ${basename(filename)}`);
}

async function check(name, operation) {
  try {
    await operation();
  } catch (error) {
    failures.push(name);
    // Playwright call logs may contain navigation URLs with OIDC codes.
    const description = error.message.split("\n")[0];
    console.error(`FAIL ${name}: ${description}`);
  }
}

async function newConsole(viewport, colorScheme = "light") {
  const context = await browser.newContext({ viewport, colorScheme });
  const page = await context.newPage();
  const errors = [];
  page.on("console", (message) => { if (message.type() === "error") errors.push(message.type()); });
  page.on("pageerror", () => errors.push("pageerror"));
  try {
    await visit(page, `${proxy}/admin`, errors);
    if (!(await context.cookies(proxy)).some((cookie) => cookie.httpOnly && cookie.secure)) {
      throw new Error("proxy session cookie is missing");
    }
    if (!(await page.locator("body").innerText()).includes("Harbour Operator")) {
      throw new Error("Server did not render the mapped operator");
    }
    return { context, page, errors };
  } catch (error) {
    await context.close();
    throw error;
  }
}

async function submitForm(page, button, browserErrors) {
  browserErrors.length = 0;
  const [response] = await Promise.all([
    page.waitForResponse((entry) => entry.request().isNavigationRequest() &&
      entry.request().method() === "POST"),
    button.click(),
  ]);
  await page.waitForLoadState("load");
  if (response.status() >= 400) throw new Error(`review form returned HTTP ${response.status()}`);
  if (new URL(page.url()).origin !== proxy) throw new Error("review left the console origin");
  await requireSafePage(page, browserErrors);
}

async function captureForms(page, suffix, errors) {
  if (!pending("token-issue-review", "S-15")) {
    await check(`token-issue-review-${suffix}`, async () => {
      await visit(page, `${proxy}/admin/tokens/issue`, errors);
      await page.locator('input[name="uid"]').fill("harbour-reviewer");
      await page.getByRole("checkbox", { name: "query", exact: true }).check();
      const reviewing = page.waitForURL((url) => url.searchParams.get("review") === "1");
      await page.getByRole("button", { name: /review claims/i }).click();
      await reviewing;
      if (!(await page.locator("body").innerText()).includes("harbour-reviewer")) {
        throw new Error("review does not show the proposed token subject");
      }
      await capture(page, "token-issue-review", suffix, errors);
    });
  }
  if (!pending("matrix author validation, export and apply review", "S-12")) {
    await check(`matrix-author-loop-${suffix}`, async () => {
      const validate = async () => {
        await visit(page, `${proxy}/admin/matrix/author`, errors);
        await page.getByRole("textbox", { name: /draft|yaml/i }).fill(
          pierContract.replace("version: 1", "version: 2"),
        );
        await submitForm(page, page.getByRole("button", { name: /validate/i }), errors);
        if (!(await page.getByText("Draft is valid.", { exact: true }).isVisible())) {
          throw new Error("Matrix did not validate the proposed draft");
        }
      };
      await validate();
      await capture(page, "matrix-author-validation", suffix, errors);
      await submitForm(page, page.getByRole("button", { name: /export/i }), errors);
      await capture(page, "matrix-author-export", suffix, errors);
      await validate();
      await page.getByText("Review apply in place", { exact: true }).click();
      const apply = page.locator('form[action="/admin/matrix/author/apply"]');
      if (!(await apply.isVisible()) || !(await apply.innerText()).includes("pier-register@2")) {
        throw new Error("apply review does not identify the draft");
      }
      await apply.scrollIntoViewIfNeeded();
      await capture(page, "asset-apply-review", suffix, errors);
    });
  }
}

async function reviewUrl(page, source, label) {
  const links = typeof label === "string" ? page.locator(label)
    : page.getByRole("link", { name: label }).filter({ hasNotText: /documentation|guide/i });
  const buttons = page.locator('form[method="get" i]').getByRole("button", { name: label });
  let target;
  if (await links.count()) {
    target = await links.first().getAttribute("href");
  } else if (typeof label !== "string" && await buttons.count()) {
    target = await buttons.first().evaluate((button) => {
      const url = new URL(button.form.action);
      url.search = new URLSearchParams(new FormData(button.form)).toString();
      return url.href;
    });
  } else {
    throw new Error("review control is missing from the console page");
  }
  const review = new URL(target, proxy);
  if (review.origin !== proxy || !review.pathname.startsWith("/admin/") ||
      review.pathname === new URL(source, proxy).pathname) {
    throw new Error("action control did not lead to a separate console review");
  }
  return review.href;
}

try {
  console.log(`Chromium ${browser.version()}, ${tls ? "TLS" : "plaintext opt-out"} variant`);
  const ids = await seed(interim);
  const extraSession = await newConsole(desktop);
  await extraSession.context.close();
  for (const viewport of [desktop, phone]) {
    const suffix = `${viewport.width}x${viewport.height}`;
    const { page, context, errors } = await newConsole(viewport);
    try {
      if (tls) {
        for (const [name, path, options = {}] of pages(ids)) {
          if (pending(name, options.pending)) continue;
          await check(`${name}-${suffix}`, async () => {
            await visit(page, (options.direct ? server : proxy) + path, errors);
            await capture(page, name, suffix, errors);
          });
        }
        for (const [name, path, label, unit] of reviews(ids)) {
          if (pending(name, unit)) continue;
          await check(`${name}-${suffix}`, async () => {
            await visit(page, proxy + path, errors);
            await visit(page, await reviewUrl(page, path, label), errors);
            await capture(page, name, suffix, errors);
          });
        }
        await captureForms(page, suffix, errors);
      } else {
        for (const [name, path, expected, unit] of plaintextPages) {
          if (pending(name, unit)) continue;
          await check(`${name}-${suffix}`, async () => {
            await visit(page, proxy + path, errors);
            if (!expected.test(await page.locator("body").innerText())) {
              throw new Error("expected transport notice is missing");
            }
            await capture(page, name, suffix, errors);
          });
        }
      }
    } finally {
      await context.close();
    }
  }
  if (tls) {
    const dark = await newConsole(desktop, "dark");
    try { await check("overview-dark", () => capture(dark.page, "overview-dark", "1440x900", dark.errors)); }
    finally { await dark.context.close(); }
  }
} catch (error) {
  failures.push("stack or sign-in");
  console.error(error.message.split("\n")[0]);
} finally {
  await browser.close();
}

if (failures.length) {
  console.error(`Browser tier failed: ${failures.join(", ")}`);
  process.exitCode = 1;
}
