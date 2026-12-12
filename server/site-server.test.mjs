// Checks the keeprun.app server against the built site. Run after the build:
//   node scripts/build-site.mjs && node --test server/site-server.test.mjs
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { createServer, request } from "node:http";
import { fileURLToPath } from "node:url";
import { handler, resolveFile, wantsMarkdown } from "./site-server.mjs";

const root = fileURLToPath(new URL("../_site", import.meta.url));
let server, base;

before(async () => {
  server = createServer(handler(root));
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  base = `http://127.0.0.1:${server.address().port}`;
});
after(() => server.close());

const get = (path, headers = {}) => fetch(base + path, { headers, redirect: "manual" });

test("pages resolve like GitHub Pages", async () => {
  for (const [path, type] of [["/", "text/html"], ["/developers", "text/html"], ["/docs/", "text/html"], ["/docs/cli.html", "text/html"], ["/llms.txt", "text/plain"], ["/style.css", "text/css"], ["/sitemap.xml", "application/xml"]]) {
    const r = await get(path);
    assert.equal(r.status, 200, path);
    assert.ok(r.headers.get("content-type").startsWith(type), `${path}: ${r.headers.get("content-type")}`);
  }
  const r = await get("/docs");
  assert.equal(r.status, 301);
  assert.equal(r.headers.get("location"), "/docs/");
});

test("install.ps1 is text, not a download", async () => {
  const r = await get("/install.ps1");
  assert.equal(r.status, 200);
  assert.ok(r.headers.get("content-type").startsWith("text/plain"));
  assert.match(await r.text(), /function Install-Keeprun/);
});

test("agents get Markdown when they ask for it", async () => {
  for (const path of ["/", "/developers", "/docs/cli.html"]) {
    const md = await get(path, { Accept: "text/markdown, text/html;q=0.5" });
    assert.ok(md.headers.get("content-type").startsWith("text/markdown"), path);
    assert.match(await md.text(), /^#/);
    assert.equal(md.headers.get("vary"), "Accept");
    const html = await get(path, { Accept: "text/html,application/xhtml+xml,*/*;q=0.8" });
    assert.ok(html.headers.get("content-type").startsWith("text/html"), path);
    assert.match(html.headers.get("link"), /rel="alternate"; type="text\/markdown"/);
  }
});

test("missing pages are real 404s", async () => {
  const r = await get("/nope");
  assert.equal(r.status, 404);
  assert.ok(r.headers.get("content-type").startsWith("text/html"));
  const j = await get("/nope", { Accept: "application/json" });
  assert.equal(j.status, 404);
  assert.equal((await j.json()).error, "Not found");
});

test("no path escapes the site folder", async () => {
  assert.equal(resolveFile(root, "/../package.json"), null);
  assert.equal(resolveFile(root, "/%2e%2e/package.json"), null);
  assert.equal(resolveFile(root, "/%00"), null);
  assert.equal((await get("/%2e%2e/Cargo.toml")).status, 404);
});

test("www goes to the apex, ETags give 304, only GET and HEAD", async () => {
  // fetch does not let a caller set Host.
  const w = await new Promise((ok, fail) =>
    request(`${base}/docs/`, { headers: { Host: "www.keeprun.app" } }, ok).on("error", fail).end());
  assert.equal(w.statusCode, 301);
  assert.equal(w.headers.location, "https://keeprun.app/docs/");
  const first = await get("/llms.txt");
  const again = await get("/llms.txt", { "If-None-Match": first.headers.get("etag") });
  assert.equal(again.status, 304);
  assert.equal((await fetch(base + "/", { method: "POST" })).status, 405);
  assert.equal((await get("/healthz")).status, 200);
});

test("Accept parsing", () => {
  assert.ok(wantsMarkdown("text/markdown"));
  assert.ok(!wantsMarkdown("text/html,*/*"));
  assert.ok(!wantsMarkdown("text/html, text/markdown;q=0.5"));
  assert.ok(!wantsMarkdown(""));
});
