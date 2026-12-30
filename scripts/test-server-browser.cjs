#!/usr/bin/env node
// Logs in to a real flequit-server with a real browser: password, identity
// provider and passkey (Chromium's virtual authenticator).
//
//   cargo build -p flequit-server && node scripts/test-server-browser.cjs [screenshot folder]
//
// Needs Playwright with Chromium. The server, its database and the identity
// provider run on this machine only and are removed afterwards.

"use strict";

const { spawn, execFileSync } = require("node:child_process");
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { chromium } = require("playwright");

const target = process.env.CARGO_TARGET_DIR ?? path.join(__dirname, "..", "target");
const binary = path.join(target, "debug", "flequit-server");
const screenshots = process.argv[2];
const email = "ann@example.com";
const password = "correct horse battery staple";

const listen = async (handler) => {
  const server = http.createServer(handler);
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  return { server, port: server.address().port };
};

// Answers with an authorization code right away, as if the person had logged in.
const startProvider = async () => {
  const issued = new Map();
  const { server, port } = await listen(async (request, response) => {
    const url = new URL(request.url, `http://127.0.0.1:${port}`);
    const json = (value) => {
      response.setHeader("Content-Type", "application/json");
      response.end(JSON.stringify(value));
    };
    if (url.pathname === "/.well-known/openid-configuration") {
      return json({
        issuer: url.origin,
        authorization_endpoint: `${url.origin}/authorize`,
        token_endpoint: `${url.origin}/token`,
      });
    }
    if (url.pathname === "/authorize") {
      const code = crypto.randomUUID();
      issued.set(code, url.searchParams.get("nonce"));
      const back = new URL(url.searchParams.get("redirect_uri"));
      back.searchParams.set("code", code);
      back.searchParams.set("state", url.searchParams.get("state"));
      response.writeHead(302, { Location: back.href });
      return response.end();
    }
    let body = "";
    for await (const chunk of request) body += chunk;
    const claims = {
      iss: url.origin,
      sub: "42",
      aud: "flequit",
      exp: Date.now() / 1000 + 60,
      nonce: issued.get(new URLSearchParams(body).get("code")),
      email,
    };
    const part = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
    json({ id_token: `${part({ alg: "none" })}.${part(claims)}.c2ln` });
  });
  return { server, issuer: `http://127.0.0.1:${port}` };
};

const freePort = async () => {
  const { server, port } = await listen(() => {});
  await new Promise((done) => server.close(done));
  return port;
};

const startServer = async (folder, issuer) => {
  const port = await freePort();
  const config = path.join(folder, "flequit-server.toml");
  fs.writeFileSync(path.join(folder, "secret"), "secret");
  fs.writeFileSync(
    config,
    `public_url = "http://localhost:${port}"
listen = "127.0.0.1:${port}"
database_url = "sqlite://${path.join(folder, "server.db")}"
storage_key_file = "storage.key"
registration = "open"

[[providers]]
kind = "oidc"
name = "corp"
label = "Example Corp"
issuer = "${issuer}"
client_id = "flequit"
client_secret_file = "secret"
`,
  );
  execFileSync(binary, ["generate-key", path.join(folder, "storage.key")]);
  const child = spawn(binary, ["--config", config, "serve"], {
    stdio: ["ignore", "inherit", "inherit"],
    env: { ...process.env, RUST_LOG: "warn" },
  });
  const url = `http://localhost:${port}`;
  for (let attempt = 0; ; attempt++) {
    try {
      await fetch(`${url}/v1/server`);
      return { child, url };
    } catch (error) {
      if (attempt > 100 || child.exitCode !== null) throw error;
      await new Promise((done) => setTimeout(done, 100));
    }
  }
};

const test = async (browser, server, appPort) => {
  const appCallback = `http://127.0.0.1:${appPort}/callback`;
  const loginPageFor = (redirect) =>
    `${server}/v1/auth/authorize?${new URLSearchParams({
      redirect_uri: redirect,
      state: "state",
      code_challenge: crypto.createHash("sha256").update("v").digest("base64url"),
      code_challenge_method: "S256",
      device_id: crypto.randomUUID(),
      device_name: "Browser test",
    })}`;
  const loginPage = loginPageFor(appCallback);
  const open = async (options = {}) => {
    const context = await browser.newContext({
      viewport: { width: 420, height: 900 },
      deviceScaleFactor: 2,
      ...options,
    });
    context.setDefaultTimeout(5000);
    const page = await context.newPage();
    page.problems = [];
    page.on("pageerror", (error) => page.problems.push(String(error)));
    page.on("console", (message) => {
      // The policy of the page blocked something it needs.
      if (/Content.Security.Policy/i.test(message.text())) page.problems.push(message.text());
    });
    return page;
  };
  const shoot = async (page, name) => {
    if (screenshots) await page.screenshot({ path: path.join(screenshots, `${name}.png`) });
  };
  const button = (page, name) => page.getByRole("button", { name, exact: true });
  const arrives = async (page) => {
    await page.waitForURL(`${appCallback}?**`);
    assert.ok(new URL(page.url()).searchParams.get("code"));
  };
  const submitPassword = async (page) => {
    await page.fill("input[type=email]", email);
    await page.fill("input[type=password]", password);
    await button(page, "Log in").click();
  };

  const page = await open();
  const cdp = await page.context().newCDPSession(page);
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

  console.log("register with a password");
  await page.goto(loginPage);
  await shoot(page, "login");
  await page.getByRole("link").first().click();
  await page.fill("input[type=email]", email);
  await page.fill("input[type=password]", password);
  await button(page, "Create an account").click();
  await arrives(page);

  console.log("a passkey nobody added does not log in");
  await page.goto(loginPage);
  await button(page, "Log in with a passkey").click();
  await page.getByText("The passkey did not work.").first().waitFor();

  console.log("add a passkey and a provider on the account page");
  await page.goto(`${server}/account`);
  await submitPassword(page);
  await page.waitForURL(`${server}/account`);
  await page.fill("input[name=name]", "My laptop");
  await button(page, "Add").click();
  await page.getByText("Passkey: My laptop").waitFor();
  await button(page, "Add Example Corp").click();
  await page.getByText(`Example Corp: ${email}`).waitFor();
  await page.goto(`${server}/account`);
  await shoot(page, "account");

  console.log("change the email address");
  const moved = `new-${email}`;
  const change = async (to) => {
    await page.locator('form[action="/account/email"] input').fill(to);
    await button(page, "Change email address").click();
    await page.getByText(`Password: ${to}`).waitFor();
  };
  await change(moved);
  await change(email);

  console.log("the last way to log in stays");
  for (const way of [`Password: ${email}`, `Example Corp: ${email}`]) {
    await button(page, `Remove ${way}`).click();
    await page.getByText(way).waitFor({ state: "detached" });
  }
  await button(page, "Remove Passkey: My laptop").click();
  await page.getByText("You cannot remove the last way to log in.").waitFor();
  await button(page, "Leave this page").click();
  await button(page, "Log in with a passkey").waitFor();

  console.log("log in with the passkey");
  await page.context().clearCookies();
  await page.goto(loginPage);
  await button(page, "Log in with a passkey").click();
  await arrives(page);

  console.log("log in with the provider, from another browser, in Japanese");
  const other = await open({ locale: "ja-JP" });
  await other.goto(loginPage);
  await shoot(other, "login-ja");
  await button(other, "Example Corp でログイン").click();
  // The identity was removed above, so this is a new person.
  await other.getByText("アカウントを作る").first().waitFor();
  await shoot(other, "new-account-ja");
  await other.getByRole("button").click();
  await arrives(other);
  await other.goto(loginPage);
  await button(other, "Example Corp でログイン").click();
  await arrives(other);
  await other.goto(`${server}/account`);
  await button(other, "Example Corp でログイン").click();
  await other.getByText(`Example Corp: ${email}`).waitFor();
  await shoot(other, "account-ja");

  console.log("delete the account");
  await button(other, "アカウントを削除する").click();
  assert.equal(await other.getByText("アカウントを削除しました").count(), 0, "it asks first");
  await other.getByLabel("元に戻せないことを確かめました").check();
  await button(other, "アカウントを削除する").click();
  await other.getByRole("heading", { name: "アカウントを削除しました" }).waitFor();
  await shoot(other, "deleted-ja");
  await other.goto(loginPage);
  await button(other, "Example Corp でログイン").click();
  await other.getByText("アカウントを作る").first().waitFor();
  await other.getByRole("button").click();
  await arrives(other);

  console.log("a phone goes back to the app by itself, or with a button");
  const phone = await open({ locale: "ja-JP" });
  const navigations = [];
  const watcher = await phone.context().newCDPSession(phone);
  await watcher.send("Page.enable");
  watcher.on("Page.frameRequestedNavigation", ({ url }) => navigations.push(url));
  await phone.goto(loginPageFor("com.varubogu.flequit:/callback"));
  await button(phone, "Example Corp でログイン").click();
  const back = phone.getByRole("link", { name: "Flequit に戻る" });
  await back.waitFor();
  await shoot(phone, "phone-ja");
  const address = await back.getAttribute("href");
  assert.match(address, /^com\.varubogu\.flequit:\/callback\?code=[^&]+&state=state$/);
  await phone.waitForTimeout(500);
  assert.ok(navigations.includes(address), `opens the app by itself: ${navigations}`);

  console.log("without scripts the other ways still work");
  const plain = await open({ javaScriptEnabled: false });
  await plain.goto(loginPage);
  assert.equal(await button(plain, "Log in with a passkey").count(), 0);
  await button(plain, "Continue with Example Corp").click();
  await arrives(plain);

  for (const each of [page, other, phone, plain]) assert.deepEqual(each.problems, []);
};

const main = async () => {
  const folder = fs.mkdtempSync(path.join(os.tmpdir(), "flequit-browser-"));
  const provider = await startProvider();
  const app = await listen((_, response) => response.end("back in the app"));
  let server;
  let browser;
  try {
    server = await startServer(folder, provider.issuer);
    browser = await chromium.launch();
    await test(browser, server.url, app.port);
    console.log("ok");
  } finally {
    await browser?.close();
    server?.child.kill();
    provider.server.close();
    app.server.close();
    fs.rmSync(folder, { recursive: true, force: true });
  }
};

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
