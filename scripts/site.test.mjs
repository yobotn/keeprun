// Checks the built website in _site/: pages, Markdown copies, JSON-LD, llms.txt, sitemap,
// robots.txt and the OpenAPI spec. Run after the build:
//   node scripts/build-site.mjs && node --test scripts/site.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const out = fileURLToPath(new URL("../_site", import.meta.url));
const read = (p) => readFileSync(join(out, p), "utf8");
const site = "https://keeprun.app";
const sitemapUrls = [...read("sitemap.xml").matchAll(/<loc>([^<]+)<\/loc>/g)].map((m) => m[1]);
// URL on the site -> file in _site.
const fileFor = (url) => {
  const path = url.slice(site.length);
  if (path === "/") return "index.html";
  if (path.endsWith("/")) return `${path.slice(1)}index.html`;
  return path.endsWith(".html") ? path.slice(1) : `${path.slice(1)}.html`;
};
const jsonld = (html) =>
  [...html.matchAll(/<script type="application\/ld\+json">([\s\S]*?)<\/script>/g)].flatMap((m) => JSON.parse(m[1])["@graph"]);

test("sitemap lists the home page, docs and standalone pages, and each exists", () => {
  for (const u of [`${site}/`, `${site}/docs/`, `${site}/developers`, `${site}/about`, `${site}/privacy`, `${site}/contact`, `${site}/docs/api.html`]) {
    assert.ok(sitemapUrls.includes(u), u);
  }
  for (const u of sitemapUrls) assert.ok(existsSync(join(out, fileFor(u))), u);
});

test("every page has a title, description, canonical URL, Markdown copy and valid JSON-LD", () => {
  for (const u of sitemapUrls) {
    const html = read(fileFor(u));
    assert.match(html, /<title>[^<]{10,}<\/title>/, u);
    assert.match(html, /<meta name="description" content="[^"]{50,}">/, u);
    assert.ok(html.includes(`<link rel="canonical" href="${u}">`), u);
    const md = html.match(/<link rel="alternate" type="text\/markdown" href="([^"]+)"/)?.[1];
    assert.ok(md?.startsWith(site), `${u} has no Markdown alternate`);
    assert.ok(read(md.slice(site.length + 1)).trim().startsWith("#"), `${md} is not Markdown`);
    assert.ok(jsonld(html).length >= 2, u);
    assert.doesNotMatch(html, /\{\{\w+\}\}|%(TITLE|DESCRIPTION|URL|MD_URL|NAME|JSONLD|MENU|BODY)%/, `${u} has a placeholder left`);
  }
});

test("home page JSON-LD describes the app, with keywords that appear on the page", () => {
  const html = read("index.html");
  const graph = jsonld(html);
  const app = graph.find((n) => n["@type"] === "SoftwareApplication");
  assert.equal(app.name, "Keeprun");
  assert.equal(app.offers.price, "0");
  const keywords = app.keywords.split(", ");
  assert.equal(keywords[0], "Windows process manager");
  const text = html.replace(/<script[\s\S]*?<\/script>/g, "").replace(/<[^>]+>/g, " ");
  for (const k of keywords) assert.ok(text.includes(k), `keyword "${k}" is not on the page`);
  assert.match(html.match(/<title>(.*)<\/title>/)[1], /Keeprun .*Windows process manager/);
  const org = graph.find((n) => n["@type"] === "Organization");
  assert.equal(org.contactPoint.url, `${site}/contact`);
  const faq = graph.find((n) => n["@type"] === "FAQPage");
  assert.ok(faq.mainEntity.length >= 5);
});

test("agent skills are served, and llms.txt links to them", () => {
  for (const name of ["keeprun", "free-port"]) {
    assert.ok(read(`skills/${name}/SKILL.md`).startsWith(`---\nname: ${name}\n`), name);
  }
  assert.ok(read("llms.txt").includes(`${site}/skills/keeprun/SKILL.md`));
});

test("API and CLI docs have the product name in the title and heading", () => {
  for (const [file, name] of [["docs/api.html", "Keeprun Agent API"], ["docs/cli.html", "Keeprun CLI"]]) {
    const html = read(file);
    assert.ok(html.includes(`<title>${name} | Keeprun docs</title>`), file);
    assert.match(html, new RegExp(`<h1[^>]*>${name}</h1>`), file);
  }
});

// Cloudflare rewrites anything shaped like an email address, so "git@github.com:..." in a
// command would become "[email protected]" with a link that returns 404.
test("docs pages switch off Cloudflare email rewriting around their text", () => {
  const html = read("docs/cli.html");
  const body = html.slice(html.indexOf("<!--email_off-->"), html.indexOf("<!--/email_off-->"));
  assert.ok(body.includes("git@github.com:"), "the git address is outside the email_off block");
});

test("llms.txt follows the llms.txt format and links to Markdown docs", () => {
  const llms = read("llms.txt");
  const lines = llms.split("\n");
  assert.equal(lines[0], "# Keeprun");
  assert.ok(lines.some((l) => l.startsWith("> ")), "summary blockquote");
  for (const h of ["## When to use Keeprun", "## How an agent uses Keeprun", "## Docs", "## Optional"]) {
    assert.ok(lines.includes(h), h);
  }
  const links = [...llms.matchAll(/\]\((https:\/\/keeprun\.app\/[^)]+)\)/g)].map((m) => m[1]);
  assert.ok(links.length >= 10);
  for (const l of links) assert.ok(existsSync(join(out, l.slice(site.length + 1))), l);
  assert.ok(read("llms-full.txt").length > read("llms.txt").length);
});

test("robots.txt allows crawling and points to the sitemap", () => {
  const robots = read("robots.txt");
  assert.match(robots, /^User-agent: \*$/m);
  assert.match(robots, /^Allow: \/$/m);
  assert.match(robots, new RegExp(`^Sitemap: ${site}/sitemap.xml$`, "m"));
});

test("404 page exists and is not indexed", () => {
  const html = read("404.html");
  assert.match(html, /<meta name="robots" content="noindex">/);
  assert.match(html, /href="\/llms.txt"/);
});

for (const file of ["openapi.json", "api/v1/openapi.json"])
test(`OpenAPI spec ${file} is 3.1 with a unique operationId, summary and responses on every operation`, () => {
  const spec = JSON.parse(read(file));
  assert.match(spec.openapi, /^3\.1\./);
  const ids = new Set();
  for (const [path, item] of Object.entries(spec.paths)) {
    for (const [method, op] of Object.entries(item)) {
      if (method === "parameters") continue;
      assert.ok(op.operationId, `${method} ${path}`);
      assert.ok(!ids.has(op.operationId), `duplicate ${op.operationId}`);
      ids.add(op.operationId);
      assert.ok(op.summary, `${op.operationId} summary`);
      assert.ok(op.responses?.["200"] || op.responses?.["201"] || op.responses?.["204"], `${op.operationId} success response`);
    }
  }
  // Every $ref resolves.
  const refs = [...JSON.stringify(spec).matchAll(/"\$ref":"#\/([^"]+)"/g)].map((m) => m[1]);
  for (const r of refs) assert.ok(r.split("/").reduce((o, k) => o?.[k], spec), r);
});

test("install.ps1 is served, ASCII, with every placeholder filled", () => {
  const ps = read("install.ps1");
  assert.ok(!ps.includes("{{"), "unfilled placeholder in install.ps1");
  assert.ok(/^[\x09\x0a\x0d\x20-\x7e]*$/.test(ps), "install.ps1 is not ASCII");
  assert.ok(ps.includes("function Install-Keeprun"));
  // exit would close the user's window when run with irm | iex.
  assert.ok(!/^\s*exit\b/m.test(ps), "install.ps1 calls exit");
  assert.ok(read("llms.txt").includes(`irm ${site}/install.ps1 | iex`));
});

test("public API is versioned in its path and documents rate limits, errors and deprecation", () => {
  const spec = JSON.parse(read("api/v1/openapi.json"));
  assert.deepEqual(spec.servers.map((s) => s.url), [site]);
  for (const p of Object.keys(spec.paths)) assert.ok(p.startsWith("/api/v1/"), p);
  assert.match(spec.info.description, /Deprecation header \(RFC 9745\)/);
  assert.match(spec.info.description, /Sunset header \(RFC 8594\)/);
  assert.match(spec.info.description, /RateLimit-Policy/);
  for (const op of Object.values(spec.paths).map((p) => p.get)) assert.ok(op.responses["429"], op.operationId);
  const docs = JSON.parse(read("api/v1/docs.json")).docs;
  assert.ok(docs.length >= 5);
  for (const d of docs) assert.ok(existsSync(join(out, d.markdownUrl.slice(site.length + 1))), d.markdownUrl);
  const dev = read("developers.md");
  for (const s of ["/api/v1/", "Deprecation", "Sunset", "RateLimit-Policy", "Retry-After", "application/problem+json"]) assert.ok(dev.includes(s), s);
  assert.ok(read("llms.txt").includes(`${site}/api/v1/openapi.json`));
});

test("release endpoint data matches the installer when there is a release", () => {
  if (!existsSync(join(out, "api/v1/release.json"))) return;
  const r = JSON.parse(read("api/v1/release.json"));
  assert.match(r.msi.sha256, /^[0-9A-F]{64}$/);
  assert.ok(read("install.ps1").includes(r.msi.url));
  assert.ok(read("install.ps1").includes(r.msi.sha256));
});

test("API catalog is an RFC 9727 linkset whose spec links exist", () => {
  const cat = JSON.parse(read(".well-known/api-catalog"));
  assert.equal(Object.keys(cat).join(), "linkset");
  for (const entry of cat.linkset) {
    assert.ok(entry.anchor);
    for (const l of entry["service-desc"]) {
      assert.equal(l.type, "application/vnd.oai.openapi+json");
      assert.ok(existsSync(join(out, l.href.slice(site.length + 1))), l.href);
    }
    assert.ok(entry["service-doc"].length);
  }
});

test("MCP server card meets the server.json limits", () => {
  const card = JSON.parse(read(".well-known/mcp/server-card.json"));
  assert.match(card.name, /^[a-zA-Z0-9.-]+\/[a-zA-Z0-9._-]+$/);
  assert.ok(card.description.length >= 1 && card.description.length <= 100, card.description);
  assert.ok(card.title.length <= 100);
  assert.ok(card.version && !/[\^~>=*x]/.test(card.version), card.version);
  assert.ok(card.websiteUrl.startsWith(site));
  assert.ok(!card.remotes, "keeprun mcp is local stdio; the card must not claim a remote");
});

const LANGS = ["en", "ar", "de", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt-BR", "ru", "tr", "uk", "zh-CN"];
test("the landing page exists in every language, with hreflang links to all of them", () => {
  for (const l of LANGS) {
    const file = l === "en" ? "index.html" : `${l}/index.html`;
    const html = read(file);
    const url = `${site}${l === "en" ? "/" : `/${l}/`}`;
    assert.ok(sitemapUrls.includes(url), url);
    assert.ok(html.startsWith(`<!doctype html>\n<html lang="${l}"${l === "ar" ? ' dir="rtl"' : ""}>`), `${file} lang`);
    for (const o of LANGS) assert.ok(html.includes(`hreflang="${o}"`), `${file} lacks hreflang ${o}`);
    assert.ok(html.includes('hreflang="x-default"'), file);
    assert.doesNotMatch(html, /\sdata-ta?="/, `${file} has a translation marker left`);
    assert.ok(html.includes(`<option value="${l}" lang="${l}" data-href="${l === "en" ? "/" : `/${l}/`}" selected>`), `${file} picker`);
    assert.equal(jsonld(html).find((n) => n["@type"] === "WebSite").inLanguage, l);
    assert.ok(jsonld(html).find((n) => n["@type"] === "FAQPage").mainEntity.length >= 5, file);
  }
  assert.ok(!existsSync(join(out, "he")), "Hebrew stays in the app only");
});

test("pages other than the landing page share the footer with links to every language", () => {
  for (const file of ["about.html", "docs/cli.html", "404.html"]) {
    const html = read(file);
    assert.match(html, /<footer class="foot">/, file);
    for (const l of LANGS) assert.ok(html.includes(`hreflang="${l}"`), `${file} lacks ${l}`);
  }
});

test("Arabic page isolates Latin runs in <bdi>, and leaves code, language links and options alone", () => {
  const ar = read("ar/index.html");
  assert.match(ar, /<bdi>\.NET<\/bdi>/, ".NET must stay whole in right-to-left text");
  assert.doesNotMatch(ar, /<(code|option|title)\b[^>]*>[^<]*<bdi>/);
  assert.doesNotMatch(ar, /lang="(?!ar)[^"]*"><bdi>/);
  assert.doesNotMatch(ar, /&\w*<bdi>|<bdi>\w+;/, "entities must not be split");
  assert.doesNotMatch(read("index.html"), /<bdi>/, "left-to-right pages are unchanged");
});

test("every link to a section of a page on the site finds that section", () => {
  const files = readdirSync(out, { recursive: true }).map((f) => f.replaceAll("\\", "/")).filter((f) => f.endsWith(".html"));
  const missing = [];
  let checked = 0;
  for (const file of files) {
    for (const [, href] of read(file).matchAll(/href="([^"]*#[^"]+)"/g)) {
      const url = new URL(href, `${site}/${file}`);
      if (url.origin !== site) continue;
      const target = fileFor(url.origin + url.pathname);
      checked++;
      const id = decodeURIComponent(url.hash.slice(1));
      if (!existsSync(join(out, target)) || !read(target).includes(`id="${id}"`)) missing.push(`${file}: ${href}`);
    }
  }
  assert.deepEqual([...new Set(missing)], []);
  assert.ok(checked > 20, `only ${checked} links checked`);
});
