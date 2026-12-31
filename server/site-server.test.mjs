// Checks the keeprun.app server against the built site. Run after the build:
//   node scripts/build-site.mjs && node --test server/site-server.test.mjs
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { createServer, request } from "node:http";
import { existsSync } from "node:fs";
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
  assert.equal(r.headers.get("vary"), "Accept");
  const j = await get("/nope", { Accept: "application/json" });
  assert.equal(j.status, 404);
  assert.ok(j.headers.get("content-type").startsWith("application/problem+json"));
  const p = await j.json();
  assert.equal(p.status, 404);
  assert.equal(p.code, "not_found");
  assert.equal(p.instance, "/nope");
  assert.match(p.resolution, /llms\.txt/);
});

test("agents asking for Markdown get a Markdown 404", async () => {
  const r = await get("/__probe-404", { Accept: "text/markdown" });
  assert.equal(r.status, 404);
  assert.ok(r.headers.get("content-type").startsWith("text/markdown"));
  assert.equal(r.headers.get("vary"), "Accept");
  const body = await r.text();
  assert.match(body, /^# Page not found/);
  assert.ok(body.length >= 20);
  assert.match(body, /\(https:\/\/keeprun\.app\/llms\.txt\)/);
  assert.match(body, /\(https:\/\/keeprun\.app\/sitemap\.xml\)/);
  const head = await fetch(base + "/__probe-404", { method: "HEAD", headers: { Accept: "text/markdown" } });
  assert.equal(head.status, 404);
  assert.equal(await head.text(), "");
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

const api = (path, headers = {}, init = {}) => fetch(base + path, { headers, redirect: "manual", ...init });
const problemOf = async (r, status, code) => {
  assert.equal(r.status, status);
  assert.ok(r.headers.get("content-type").startsWith("application/problem+json"), r.headers.get("content-type"));
  const p = await r.json();
  for (const k of ["type", "title", "status", "detail", "instance", "code", "resolution"]) assert.ok(k in p, k);
  assert.equal(p.status, status);
  assert.equal(p.code, code);
  return p;
};

test("public API: v1 endpoints are JSON with rate-limit fields", async () => {
  for (const path of ["/api/v1/docs", "/api/v1/openapi.json"]) {
    const r = await api(path);
    assert.equal(r.status, 200, path);
    assert.ok(r.headers.get("content-type").startsWith("application/json"), path);
    assert.equal(r.headers.get("ratelimit-policy"), '"api";q=120;w=60');
    assert.match(r.headers.get("ratelimit"), /^"api";r=\d+;t=\d+$/);
    assert.match(r.headers.get("link"), /rel="service-desc"/);
    await r.json();
  }
  const docs = await (await api("/api/v1/docs")).json();
  assert.ok(docs.docs.some((d) => d.name === "cli" && d.markdownUrl.endsWith("/docs/cli.md")));
  const rel = await api("/api/v1/release");
  if (existsSync(`${root}/api/v1/release.json`)) {
    assert.equal(rel.status, 200);
    assert.match((await rel.json()).version, /^\d+\.\d+\.\d+/);
  } else {
    await problemOf(rel, 404, "no_release");
  }
});

test("public API: errors are problem+json whatever the Accept header", async () => {
  for (const accept of [undefined, "text/html", "*/*"]) {
    const p = await problemOf(await api("/api/v1/nope", accept ? { Accept: accept } : {}), 404, "not_found");
    assert.match(p.resolution, /\/api\/v1\/release/);
  }
  // The data files are only reachable through their routes.
  await problemOf(await api("/api/v1/docs.json"), 404, "not_found");
  await problemOf(await api("/api"), 404, "not_found");
  const post = await api("/api/v1/docs", {}, { method: "POST" });
  assert.equal(post.headers.get("allow"), "GET, HEAD");
  await problemOf(post, 405, "method_not_allowed");
  const page = await api("/", { Accept: "application/json" }, { method: "DELETE" });
  await problemOf(page, 405, "method_not_allowed");
});

test("public API: 429 with Retry-After once a client is over the limit, per CF-Connecting-IP", async () => {
  let t = 0;
  const s = createServer(handler(root, "https://keeprun.app", { rate: { name: "api", limit: 2, windowSec: 60 }, now: () => t }));
  await new Promise((r) => s.listen(0, "127.0.0.1", r));
  const b = `http://127.0.0.1:${s.address().port}`;
  const hit = (ip) => fetch(b + "/api/v1/docs", { headers: { "CF-Connecting-IP": ip } });
  try {
    assert.match((await hit("1.1.1.1")).headers.get("ratelimit"), /r=1;t=60/);
    assert.match((await hit("1.1.1.1")).headers.get("ratelimit"), /r=0;t=60/);
    t = 15_000;
    const over = await hit("1.1.1.1");
    assert.equal(over.headers.get("retry-after"), "45");
    assert.equal(over.headers.get("ratelimit"), '"api";r=0;t=45');
    await problemOf(over, 429, "rate_limit_exceeded");
    assert.equal((await hit("2.2.2.2")).status, 200, "another client has its own quota");
    t = 60_000;
    assert.equal((await hit("1.1.1.1")).status, 200, "a new window starts");
  } finally {
    s.close();
  }
});

test("public API: deprecated routes send Deprecation, Sunset and a deprecation link", async () => {
  const deprecations = {
    "/api/v1/docs": { deprecation: new Date("2027-01-01T00:00:00Z"), sunset: new Date("2027-07-01T00:00:00Z"), link: "https://keeprun.app/developers" },
  };
  const s = createServer(handler(root, "https://keeprun.app", { deprecations }));
  await new Promise((r) => s.listen(0, "127.0.0.1", r));
  try {
    const r = await fetch(`http://127.0.0.1:${s.address().port}/api/v1/docs`);
    assert.equal(r.status, 200);
    assert.equal(r.headers.get("deprecation"), "@1798761600");
    assert.equal(r.headers.get("sunset"), "Thu, 01 Jul 2027 00:00:00 GMT");
    assert.match(r.headers.get("link"), /<https:\/\/keeprun\.app\/developers>; rel="deprecation"/);
    assert.equal((await fetch(`http://127.0.0.1:${s.address().port}/api/v1/openapi.json`)).headers.get("deprecation"), null);
  } finally {
    s.close();
  }
});

test("well-known discovery files have their registered types", async () => {
  const cat = await get("/.well-known/api-catalog");
  assert.equal(cat.status, 200);
  assert.equal(cat.headers.get("content-type"), 'application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727"');
  assert.ok(Array.isArray((await cat.json()).linkset));
  const self = '<https://keeprun.app/.well-known/api-catalog>; rel="api-catalog"';
  assert.equal(cat.headers.get("link"), self);
  const head = await fetch(base + "/.well-known/api-catalog", { method: "HEAD" });
  assert.equal(head.status, 200);
  assert.equal(head.headers.get("link"), self);
  assert.ok((await get("/")).headers.get("link").includes(self), "pages point to the catalog");
  const card = await get("/.well-known/mcp/server-card.json");
  assert.equal(card.status, 200);
  assert.ok(card.headers.get("content-type").startsWith("application/mcp-server-card+json"));
  assert.equal((await card.json()).name, "app.keeprun/keeprun");
});

// Google reported these as "crawled, not indexed"; the headers say that this is on purpose.
test("search engines list pages only: Markdown copies name their page, data files are noindex", async () => {
  for (const [path, page] of [["/docs/cli.md", "/docs/cli.html"], ["/index.md", "/"], ["/developers.md", "/developers"], ["/docs/index.md", "/docs/"]]) {
    const r = await get(path);
    assert.equal(r.status, 200, path);
    assert.equal(r.headers.get("link"), `<https://keeprun.app${page}>; rel="canonical"`, path);
    assert.equal(r.headers.get("x-robots-tag"), null, path);
  }
  for (const path of ["/llms.txt", "/llms-full.txt", "/latest.json", "/install.ps1", "/skills/free-port/SKILL.md", "/api/v1/docs", "/api/v1/openapi.json", "/.well-known/api-catalog", "/.well-known/mcp/server-card.json"]) {
    const r = await get(path);
    if (path === "/latest.json" && r.status === 404) continue;
    assert.equal(r.status, 200, path);
    assert.equal(r.headers.get("x-robots-tag"), "noindex", path);
  }
  for (const path of ["/", "/docs/cli.html", "/developers", "/robots.txt", "/sitemap.xml", "/style.css"]) {
    assert.equal((await get(path)).headers.get("x-robots-tag"), null, path);
  }
  assert.match((await get("/.well-known/api-catalog")).headers.get("link"), /rel="api-catalog"/);
});

// fetch() cleans the path up first, so these go over a plain socket.
test("odd request lines get an answer and leave the server running", async () => {
  const { connect } = await import("node:net");
  const raw = (line) =>
    new Promise((done, fail) => {
      const s = connect(Number(new URL(base).port), "127.0.0.1", () => s.write(`${line} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n`));
      let text = "";
      s.on("data", (d) => (text += d)).on("end", () => done(text)).on("error", fail);
    });
  assert.match(await raw("GET //"), /^HTTP\/1.1 200/);
  assert.match(await raw("GET http://["), /^HTTP\/1.1 400/);
  assert.doesNotMatch(await raw("GET //docs"), /Location: \/\/docs/i);
  assert.equal((await get("/")).status, 200);
});
