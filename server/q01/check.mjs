// SPDX-License-Identifier: Apache-2.0
import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";

const upstream = process.env.Q01_PASS === "upstream";
const dry = process.env.Q01_MODE === "dry";
const server = upstream ? "http://server:8080" : "https://server:8080";
const matrix = "https://matrix:8180";
const proxy = process.env.Q01_ORIGIN;
const review = "/admin/matrix/actions/sync/harbour-register";
const banner = /TLS terminated upstream/;
const transport = /(?:Server|Matrix) (?:listener serves|accepts) plain HTTP/i;
const cookie = "__Host-munarium_console";
const proxyCookie = /^_oauth2_proxy(?:_\d+)?$/;
const management = process.env.SMOKE_MGMT;
const forwarded = {
  "X-Forwarded-User": "fictional",
  "X-Forwarded-Email": "fictional@example.test",
  "X-Forwarded-Groups": "management",
  "X-Forwarded-Access-Token": "fictional",
  "X-Auth-Request-User": "fictional",
  "X-Auth-Request-Email": "fictional@example.test",
  "X-Auth-Request-Groups": "management",
  "Remote-User": "fictional",
};

async function request(origin, path, options = {}) {
  return fetch(origin + path, {
    redirect: "manual", signal: AbortSignal.timeout(5000), ...options,
  });
}

async function ready(origin, path) {
  const deadline = Date.now() + 75_000;
  while (Date.now() < deadline) {
    const response = await request(origin, path).catch((error) => {
      if (/CERT|SELF_SIGNED|VERIFY_LEAF|SSL/i.test(error.cause?.code ?? "")) {
        throw new Error(`Readiness TLS verification failed at ${origin}`);
      }
      return null;
    });
    if (response?.ok) return response;
    await delay(1000);
  }
  throw new Error(`Readiness timed out at ${origin}`);
}

async function seed() {
  await Promise.all([ready(server, "/version"), ready(matrix, "/version"),
    ready("https://proxy:4180", "/ping"), ready("https://lens:8787", "/readyz")]);
  async function write(origin, path, token, body) {
    const response = await request(origin, path, {
      method: "POST",
      headers: {
        authorization: `Bearer ${token}`,
        "x-munarium-uid": "q01-fixture",
        "content-type": body ? "text/yaml" : "application/json",
      },
      body,
    });
    if (!response.ok) throw new Error(`Fixture request failed at ${path} (${response.status})`);
    return response;
  }
  await write(server, "/v1/providers", process.env.SMOKE_RW, `apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {name: harbour-lens, version: 1}
spec:
  provider: openai-compatible
  endpoint: https://lens:8787/v1
  models:
    embed: [lens-reference/embedding-v1-64d]
    rerank: [lens-reference/rerank-v1]
  inference:
    embedDimensions: 64
    allowTestBackend: true
  budgets: {dailyTotalTokens: 10000}
`);
  const probe = await write(server, "/v1/providers/harbour-lens/inference-probe", management);
  if (!(await probe.json()).passed) throw new Error("Fixture request failed: Server could not qualify Lens over HTTPS");
  await write(matrix, "/v1/assets", process.env.SMOKE_MATRIX_RW, `apiVersion: munarium.ioka.io/v1
kind: DataSource
metadata: {name: harbour-register, version: 1}
spec:
  adapter: postgres
  connection: {host: postgres, database: source, schema: public, sslmode: require}
  credentialRef: source-reader
  egress: {allowHosts: [postgres]}
  role:
    mustBe: {readOnly: true, subjectToRowSecurity: true, notOwner: true}
  authorization: {strategy: source_native}
  limits: {maxRows: 100, maxBytes: 65536, statementTimeoutMs: 3000, budgetPerHour: 500}
  snapshot: {kind: pg_snapshot, replayLevel: sealed_result}
  schemaFingerprint: {onDrift: refuse}
  sync:
    mode: cdc
    entity: {table: piers, key: [id]}
    projection: [id, name, opened]
`);
}

let failed = false;
async function check(label, test) {
  try {
    await test();
    console.log(`PASS ${label}`);
  } catch (error) {
    failed = true;
    // Only assertions with fixed messages and status codes may reach output.
    const detail = Number.isInteger(error.actual) ? ` (status/count ${error.actual})` : "";
    console.log(`FAIL ${label}${detail}`);
  }
}

async function signIn(browser, identity, path = "/admin") {
  const page = await browser.newPage();
  page.setDefaultTimeout(10_000);
  page.setDefaultNavigationTimeout(15_000);
  await page.goto(`${proxy}/oauth2/start?rd=${encodeURIComponent(path)}`);
  const [response] = await Promise.all([
    page.waitForResponse((res) => new URL(res.url()).pathname === path &&
      res.url().startsWith(proxy) && res.status() >= 200 && res.status() < 500),
    page.getByRole("link", { name: identity, exact: true }).click(),
  ]);
  await page.waitForLoadState();
  return { page, response };
}

async function signInAgain(page, identity) {
  const link = page.getByRole("link", { name: "Sign in again" });
  const start = new URL(await link.getAttribute("href"), proxy);
  assert.equal(start.origin, proxy);
  assert.equal(start.pathname, "/oauth2/start");
  assert.equal(start.searchParams.get("rd"), "/admin");
  assert.match(start.searchParams.get("nonce"), /^mcs-[0-9a-f]{32}$/);
  const opened = page.waitForResponse((response) => response.url() === proxy + "/admin");
  await link.click();
  if (identity) {
    await page.getByRole("link", { name: identity, exact: true }).click();
  }
  const response = await opened;
  assert.equal(response.status(), 200);
  assert.ok((await page.context().cookies(proxy)).some((item) => item.name === cookie));
  return response;
}

async function expectRefreshRefusal(browser, savedCookies, heading) {
  assert.ok(savedCookies.some((item) => proxyCookie.test(item.name)));
  const context = await browser.newContext();
  try {
    await context.addCookies(savedCookies);
    const page = await context.newPage();
    const deadline = Date.now() + 12_000;
    while (Date.now() < deadline) {
      const response = await page.goto(proxy + "/admin");
      assert.equal(response.status(), 401);
      assert.equal(await page.getByRole("heading", { name: heading, exact: true }).count(), 1);
      assert.equal((await context.cookies(proxy)).filter((item) => item.name === cookie).length, 0);
      const cookies = await response.headersArray();
      if (cookies.some(({ name, value }) =>
        name.toLowerCase() === "set-cookie" && proxyCookie.test(value.split("=", 1)[0]) &&
        !value.toLowerCase().includes("max-age=0"))) return;
      await delay(500);
    }
    assert.fail("Proxy did not renew its session cookie");
  } finally {
    await context.close();
  }
}

async function breakGlass(browser) {
  const page = await browser.newPage();
  await page.goto(server + "/admin/login?token=1");
  await page.locator('input[name="token"]').fill(management);
  await page.locator('form button[type="submit"]').click();
  await page.goto(server + "/admin/operators");
  assert.match(await page.locator("body").innerText(), /break-glass management token/i);
}

async function directChecks(browser) {
  await check("Matrix verified Server HTTPS at startup", async () => {
    const serverVersion = await (await request(server, "/version")).json();
    const matrixVersion = await (await request(matrix, "/version")).json();
    assert.ok(serverVersion.version && matrixVersion.server_version === serverVersion.version);
  });
  await check("Direct forwarded headers refused by Server", async () => {
    const response = await request(server, "/admin", { headers: forwarded });
    assert.ok([302, 303, 401, 403].includes(response.status));
    if (response.status < 400) assert.match(response.headers.get("location") ?? "", /login|oauth2/);
  });
  await check("Direct forwarded headers refused by Matrix", async () => {
    const response = await request(matrix, "/v1/journal", { headers: forwarded });
    assert.ok([401, 403].includes(response.status));
  });
  await check("Break-glass sign-in works and is labelled", () => breakGlass(browser));
}

async function transportChecks(page, response) {
  const prefix = upstream ? "Upstream" : "Main";
  await check(`${prefix} console session cookie is Secure`, async () => {
    const cookies = await page.context().cookies(proxy);
    assert.ok(cookies.some((item) => item.name === cookie && item.secure));
    assert.ok(cookies.some((item) => proxyCookie.test(item.name) && item.secure));
  });
  await check(`${prefix} console sends HSTS`, async () => {
    assert.match(await response.headerValue("strict-transport-security") ?? "", /max-age=[1-9]/);
  });
  await check(upstream ? "Upstream transport item present" : "Main transport item absent", async () => {
    const overview = await page.locator("main").innerText();
    if (upstream) assert.match(overview, /Server listener serves plain HTTP \(TLS terminated upstream\)/i);
    else assert.doesNotMatch(overview, transport);
  });
  await check(upstream ? "Upstream banner on console pages" : "Main plaintext banner absent", async () => {
    for (const path of ["/admin", "/admin/operators", "/admin/settings", "/admin/console-sessions"]) {
      assert.equal((await page.goto(proxy + path)).status(), 200);
      const content = await page.locator("body").innerText();
      assert.equal(banner.test(content), upstream);
      assert.doesNotMatch(content, /This console is served without TLS/);
    }
  });
}

async function exercise(browser) {
  let mgmt;
  await check(upstream ? "Upstream sign-in" : "Mapped management sign-in", async () => {
    mgmt = await signIn(browser, "management");
    assert.equal(mgmt.response.status(), 200);
    assert.match(await mgmt.page.locator("body").innerText(), /\bmgmt\b/i);
  });
  await transportChecks(mgmt?.page, mgmt?.response);
  if (upstream) return;

  await check("Proxy sign-in uses at least three secure session-cookie chunks", async () => {
    const chunks = (await mgmt.page.context().cookies(proxy))
      .filter((item) => /^_oauth2_proxy_\d+$/.test(item.name));
    assert.ok(chunks.length >= 3);
    assert.ok(chunks.every((item) => item.secure));
  });
  await check("Refused console handle on the login page is cleared without reissue", async () => {
    const { page } = await signIn(browser, "management");
    assert.ok((await page.context().cookies(proxy)).some((item) => item.name === cookie));
    await page.context().addCookies([{ name: cookie, value: "refused-fixture-handle", url: proxy + "/", secure: true }]);
    assert.equal((await page.goto(proxy + "/admin/login")).status(), 401);
    assert.equal((await page.context().cookies(proxy)).filter((item) => item.name === cookie).length, 0);
    assert.equal(await page.getByRole("link", { name: "Sign in again" }).count(), 1);
    await page.context().close();
  });

  let viewer;
  await check("Mapped viewer can read and sees no actions", async () => {
    viewer = await signIn(browser, "viewer", "/admin/matrix/sources/harbour-register");
    assert.equal(viewer.response.status(), 200);
    assert.match(await viewer.page.locator("body").innerText(), /harbour-register/);
    assert.equal(await viewer.page.locator('form[method="post"]:not([action="/admin/logout"]), a[href*="/actions/sync/"]').count(), 0);
    assert.equal((await viewer.page.request.post(proxy + review, { maxRedirects: 0 })).status(), 403);
  });
  for (const [identity, label] of [["unmapped", "Unmapped sign-in refused by Server"], ["overage", "Group overage refused"]]) {
    await check(label, async () => {
      const { page, response } = await signIn(browser, identity);
      assert.equal(response.status(), 403);
      const body = await page.locator("body").innerText();
      assert.match(body, /no applicable access rule/);
      assert.ok(!body.includes(identity));
    });
  }
  await check("Group overage gets its own refusal reason", async () => {
    const response = await request("http://server:9090", "/metrics");
    assert.equal(response.status, 200);
    assert.match(await response.text(), /munarium_console_signin_refused_total\{reason="group-overage"\} [1-9]/);
  });
  await check("Management submits Matrix source sync through console", async () => {
    const { page } = mgmt;
    await page.goto(proxy + review);
    await page.locator('form[method="post"].confirm button[type="submit"]').click();
    assert.match(await page.locator("body").innerText(), /Matrix answered successfully/);
    assert.equal(await page.getByRole("link", { name: "Matrix journal", exact: true }).count(), 1);
  });
  let revokedCookies;
  await check("Session revocation refuses repeated reloads with the same proxy cookie", async () => {
    const { page } = mgmt;
    await page.goto(proxy + "/admin/console-sessions");
    const row = page.getByRole("row").filter({ hasText: /viewer/ });
    const action = row.locator('form[action$="/revoke"]');
    const path = await action.getAttribute("action");
    const id = path.split("/").at(-2);
    await action.locator("button").click();
    await page.locator('input[name="confirm"]').fill(id);
    revokedCookies = await viewer.page.context().cookies(proxy);
    // Age the saved proxy state before ending the session, so the very
    // next request can exercise refresh without delaying deliberate re-entry.
    await delay(6000);
    await page.getByRole("button", { name: "revoke this session" }).click();
    // Remove just the Server cookie to exercise session creation too.
    const first = (await viewer.page.goto(proxy + "/admin/")).status();
    await viewer.page.context().clearCookies({ name: cookie });
    const second = (await viewer.page.reload()).status();
    assert.equal(second, 401);
    assert.equal(first, 401);
    assert.equal(await viewer.page.getByRole("heading", { name: "Session revoked" }).count(), 1);
  });
  await check("F5 revoke: revoked browser stays refused after proxy refresh", () =>
    expectRefreshRefusal(browser, revokedCookies, "Session revoked"));
  await check("F4 revoke: immediate deliberate sign-in accepts a backdated ID token", async () => {
    await signInAgain(viewer.page);
    assert.equal((await viewer.page.goto(proxy + "/admin/")).status(), 200);
  });

  let signedOutCookies;
  await check("Sign-out clears IdP SSO and reopening the console requires sign-in", async () => {
    const { page } = mgmt;
    await page.goto(proxy + "/admin");
    signedOutCookies = await page.context().cookies(proxy);
    const sessionCookies = signedOutCookies.filter((item) => proxyCookie.test(item.name));
    await delay(6000);
    const provider = new URL(process.env.Q01_SIGN_OUT_URL);
    const [serverLogout, proxyLogout, providerLogout, landing] = await Promise.all([
      page.waitForResponse((response) => new URL(response.url()).pathname === "/admin/logout"),
      page.waitForResponse((response) => new URL(response.url()).pathname === "/oauth2/sign_out"),
      page.waitForResponse((response) => new URL(response.url()).pathname === provider.pathname),
      page.waitForResponse((response) => response.url() === proxy + "/"),
      page.locator('form[action="/admin/logout"] button').click(),
    ]);
    const proxyTarget = new URL(await serverLogout.headerValue("location"), proxy);
    assert.equal(proxyTarget.pathname, "/oauth2/sign_out");
    assert.equal(proxyTarget.searchParams.get("rd"), provider.href);
    assert.equal(await proxyLogout.headerValue("location"), provider.href);
    const cleared = (await proxyLogout.headersArray())
      .filter(({ name }) => name.toLowerCase() === "set-cookie")
      .map(({ value }) => value.split("=", 1)[0]);
    assert.ok(sessionCookies.length >= 3 && sessionCookies.every(({ name }) => cleared.includes(name)));
    assert.equal(await providerLogout.headerValue("location"), proxy + "/");
    assert.equal(landing.status(), 200);
    assert.equal(await landing.headerValue("cache-control"), "no-store");
    assert.match(await landing.headerValue("vary"), /\bcookie\b/i);
    assert.equal(page.url(), proxy + "/");
    assert.equal(await page.getByRole("heading", { name: "Signed out", exact: true }).count(), 1);
    const cookies = await page.context().cookies(proxy);
    assert.equal(cookies.filter((item) => item.name === cookie || proxyCookie.test(item.name)).length, 0);
  });
  await check("F5 sign-out: signed-out browser stays refused after proxy refresh", () =>
    expectRefreshRefusal(browser, signedOutCookies, "Signed out"));
  await check("F4 sign-out: immediate deliberate sign-in accepts a backdated ID token", async () => {
    await signInAgain(mgmt.page, "management");
    assert.ok(!(await mgmt.page.context().cookies(proxy)).some((item) => item.name === "__Host-munarium_reentry"));
  });
  await check("Ordinary fresh browser sign-in works after deliberate re-entry", async () => {
    for (const identity of ["viewer", "management"]) {
      const { page, response } = await signIn(browser, identity);
      try {
        assert.equal(response.status(), 200);
        assert.ok((await page.context().cookies(proxy)).some((item) => item.name === cookie));
      } finally {
        await page.context().close();
      }
    }
  });
}

try {
  if (process.argv.includes("seed")) {
    await seed();
  } else if (process.argv.includes("server-ready")) {
    await ready(server, "/version");
  } else if (process.argv.includes("ready")) {
    await Promise.all([ready(server, "/version"), ready(matrix, "/version"),
      ready("https://proxy:4180", "/ping")]);
  } else {
    const browser = await chromium.launch({
      executablePath: process.env.SMOKE_CHROMIUM,
      args: ["--no-sandbox"],
    });
    try {
      if (!upstream) await directChecks(browser);
      if (dry) await exercise(browser);
    } finally {
      await browser.close();
    }
  }
} catch (error) {
  const detail = /^(Fixture request failed|Readiness )/.test(error.message) ? error.message : "see readiness and fixture configuration";
  console.log(`FAIL Qualification setup or browser (${detail})`);
  failed = true;
}
process.exitCode = failed ? 1 : 0;
