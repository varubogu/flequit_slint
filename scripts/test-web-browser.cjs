#!/usr/bin/env node
// Logs in to the web page with a real browser, approves it with the recovery
// key, and signs it out from another one. Then somebody new starts without the
// app, with a passkey.
//
//   cargo build -p flequit-sync-tests --example web_preview
//   node scripts/test-web-browser.cjs [screenshot folder]
//
// Needs Playwright with Chromium, the built page (web/README.md) and port 8080.
// The server runs on this machine only, and its data is removed afterwards.

"use strict";

const { spawn } = require("node:child_process");
const assert = require("node:assert/strict");
const path = require("node:path");
const { chromium } = require("playwright");

const target = process.env.CARGO_TARGET_DIR ?? path.join(__dirname, "..", "target");
const binary = path.join(target, "debug", "examples", "web_preview");
const screenshots = process.argv[2];
const address = "http://localhost:8080/app/";

const startServer = async () => {
  const child = spawn(binary, ["--wait"], { stdio: ["ignore", "pipe", "inherit"] });
  let output = "";
  await new Promise((done, failed) => {
    child.stdout.on("data", (text) => {
      output += text;
      if (/Recovery key: .*\n/.test(output)) done();
    });
    child.on("exit", (code) => failed(new Error(`the server ended with ${code}`)));
  });
  const [, email, password] = output.match(/Log in as (\S+) with the password: (.*)/);
  const [, key] = output.match(/Recovery key: (.*)/);
  return { child, email, password, key };
};

const main = async () => {
  const { child, email, password, key } = await startServer();
  const browser = await chromium.launch({ args: ["--no-proxy-server"] });
  const problems = [];
  try {
    const open = async () => {
      const context = await browser.newContext({ locale: "en-US" });
      const page = await context.newPage();
      page.setDefaultTimeout(20000);
      page.on("console", (message) => {
        if (/Content Security Policy/.test(message.text())) problems.push(message.text());
      });
      return { context, page };
    };
    const shoot = async (page, name) => {
      if (screenshots) await page.screenshot({ path: path.join(screenshots, `${name}.png`) });
    };
    const logIn = async (page) => {
      await page.waitForURL(/\/v1\/auth\/authorize/);
      await page.fill("input[name=email]", email);
      await page.fill("input[name=password]", password);
      await page.press("input[name=password]", "Enter");
      await page.waitForURL(address);
    };
    const title = (page) => page.locator("#message h1").textContent();
    const isRunning = (page) =>
      page.waitForFunction(() => !document.getElementById("status") && document.getElementById("message").hidden);

    console.log("log in and wait for approval");
    const { context, page } = await open();
    await page.goto(address);
    await logIn(page);
    assert.equal(await title(page), "Approve this browser");
    assert.match(await page.locator("#message .code").textContent(), /^\d{6} \d{6}$/);
    await shoot(page, "waiting");
    // Still waiting after opening the page again.
    const code = await page.locator("#message .code").textContent();
    await page.reload();
    assert.equal(await page.locator("#message .code").textContent(), code);

    console.log("approve with the recovery key");
    const enter = async (on, text) => {
      await on.fill("#message input", text);
      await on.click("#message button[type=submit]");
    };
    for (const wrong of ["nonsense!", key.replace(/^./, (c) => (c === "A" ? "B" : "A"))]) {
      await enter(page, wrong);
      await page.waitForFunction(() => /not the recovery key/.test(document.body.textContent));
    }
    await enter(page, key.toLowerCase().replaceAll("-", " "));
    await isRunning(page);
    await page.waitForTimeout(500);
    await shoot(page, "running");

    console.log("nothing is left in the browser but cookies it cannot read");
    const kept = await page.evaluate(async () => [
      localStorage.length,
      sessionStorage.length,
      (await indexedDB.databases()).length,
      document.cookie,
      location.search,
    ]);
    assert.deepEqual(kept, [0, 0, 0, "", ""]);
    const cookies = await context.cookies();
    const session = cookies.find((cookie) => cookie.name.endsWith("flequit-session"));
    assert.ok(session.httpOnly && session.sameSite === "Strict");
    await page.reload();
    await isRunning(page);

    console.log("sign out while waiting");
    const second = await open();
    await second.page.goto(address);
    await logIn(second.page);
    await second.page.click("text=Sign out");
    await second.page.waitForFunction(() => /You are signed out/.test(document.body.textContent));
    assert.equal((await second.context.cookies()).some((c) => c.name.endsWith("flequit-session")), false);
    await second.page.click("#message button");
    await logIn(second.page);

    console.log("sign out from another browser");
    await enter(second.page, key);
    await isRunning(second.page);
    const ended = await second.page.evaluate(async () => {
      const send = async (method, path, token) => {
        const headers = token ? { Authorization: `Bearer ${token}` } : { "Content-Type": "application/json" };
        const body = token ? undefined : "{}";
        return (await (await fetch(path, { method, headers, body })).json()).data;
      };
      const { access_token: token } = await send("POST", "/v1/web/session/renew");
      const { sessions } = await send("GET", "/v1/auth/sessions", token);
      const others = sessions.filter((one) => one.is_browser && !one.is_current);
      for (const one of others) await send("DELETE", `/v1/auth/sessions/${one.id}`, token);
      return others.length;
    });
    assert.equal(ended, 1);
    await page.waitForFunction(() => /You are signed out/.test(document.body.textContent), null, {
      timeout: 40000,
    });
    await shoot(page, "signed-out");

    console.log("start without the app");
    const fresh = await open();
    const starter = fresh.page;
    const cdp = await fresh.context.newCDPSession(starter);
    await cdp.send("WebAuthn.enable");
    await cdp.send("WebAuthn.addVirtualAuthenticator", {
      options: {
        protocol: "ctap2",
        transport: "internal",
        hasResidentKey: true,
        hasUserVerification: true,
        isUserVerified: true,
        automaticPresenceSimulation: true,
      },
    });
    const press = (name) => starter.getByRole("button", { name, exact: true }).click();
    const shows = (text) => starter.getByRole("heading", { name: text, exact: true }).waitFor();
    const fill = async () => {
      await starter.fill("input[name=email]", "new@example.com");
      await starter.fill("input[name=password]", password);
      await starter.press("input[name=password]", "Enter");
    };
    await starter.goto(address);
    await starter.waitForURL(/\/v1\/auth\/authorize/);
    await starter.getByRole("link").first().click();
    await fill();
    await starter.waitForURL(address);
    await shows("There is nothing on this account yet");
    assert.equal(await starter.locator("#message input").count(), 0, "a password is not enough");
    await shoot(starter, "password-only");

    await press("Change how you log in");
    await fill();
    await starter.fill("input[name=name]", "My laptop");
    await press("Add");
    await starter.getByText("Passkey: My laptop").waitFor();
    await starter.goto(address);
    await press("Log in again");
    await press("Log in with a passkey");
    await starter.waitForURL(address);
    await starter.locator("#message input").waitFor();
    await shoot(starter, "start");
    await starter.fill("#message input", "Ann");
    await press("Start without the app");
    await shows("Write down your recovery key");
    const made = await starter.locator("#message .secret").textContent();
    assert.match(made, /^([A-Z2-7]{4}-){12}[A-Z2-7]{4}$/);
    await shoot(starter, "recovery-key");
    await press("I have kept it");
    await enter(starter, key);
    await starter.getByText("This is not the key that was shown.").waitFor();
    await press("Show it again");
    assert.equal(await starter.locator("#message .secret").textContent(), made);
    await press("I have kept it");
    await shoot(starter, "check-key");

    // The answer gets lost, but the server has done it.
    await starter.route("**/v1/web/start", async (route) => {
      await route.fetch();
      await route.abort();
    });
    await enter(starter, made.toLowerCase());
    await isRunning(starter);
    assert.equal((await starter.content()).includes(made), false);
    await starter.waitForTimeout(1500);
    await shoot(starter, "started");
    await starter.reload();
    await isRunning(starter);

    console.log("the passkey and the recovery key let the next browser in");
    await starter.goto(`${address}?signed-out`);
    await fresh.context.clearCookies();
    await press("Log in");
    await press("Log in with a passkey");
    await starter.waitForURL(address);
    await isRunning(starter);
    const plain = await open();
    await plain.page.goto(address);
    await plain.page.waitForURL(/\/v1\/auth\/authorize/);
    await plain.page.fill("input[name=email]", "new@example.com");
    await plain.page.fill("input[name=password]", password);
    await plain.page.press("input[name=password]", "Enter");
    await plain.page.waitForURL(address);
    assert.equal(await title(plain.page), "Approve this browser");
    await enter(plain.page, made);
    await isRunning(plain.page);

    assert.deepEqual(problems, []);
    console.log("ok");
  } finally {
    await browser.close();
    child.kill();
  }
};

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
