// keeprun.app: serves the built website (_site) on the yobotn server, behind Cloudflare Tunnel.
// Node's own modules only, so a deploy is a file copy and a pm2 reload, with nothing to install.
//
// What GitHub Pages could not do:
//   - real 404 status with the 404 page, or JSON for clients that ask for JSON
//   - Markdown for agents: Accept: text/markdown gets the page's .md twin (Vary: Accept)
//   - install.ps1 as text/plain, .md as text/markdown
//   - cache headers per kind of file; latest.json is never cached for long
//   - Link headers to the Markdown twin and llms.txt
//   - www.keeprun.app -> keeprun.app (301)
//   - errors agents can read: RFC 9457 problem+json for /api/ and JSON clients, Markdown 404s
//     for Accept: text/markdown
//   - the public web API under /api/v1/ (site/api-v1.openapi.json) with RateLimit-Policy and
//     RateLimit fields, Retry-After on 429, and Deprecation/Sunset headers when an operation
//     is retired
//   - content types for /.well-known/api-catalog (RFC 9727) and the MCP server card
//   - search engines list pages only: a Markdown copy names its page as canonical, and data
//     files (JSON, llms.txt, install.ps1, skills, /api/) send X-Robots-Tag: noindex. Agents
//     still fetch them all; robots.txt blocks nothing.
//
// Env: BIND (default 127.0.0.1:3000), SITE_DIR (default ../_site next to this file).
import { createServer } from "node:http";
import { createReadStream, statSync } from "node:fs";
import { extname, join, normalize, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".md": "text/markdown; charset=utf-8",
  ".txt": "text/plain; charset=utf-8",
  ".ps1": "text/plain; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".xml": "application/xml; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".gif": "image/gif",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".woff2": "font/woff2",
};

// Files whose type is not given by their extension.
const WELL_KNOWN = {
  "/.well-known/api-catalog": 'application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727"',
  "/.well-known/mcp/server-card.json": "application/mcp-server-card+json; charset=utf-8",
};

// Public web API, version 1: route -> file in <root>/api/v1. Nothing else under /api/ exists.
const API = {
  "/api/v1/release": "release.json",
  "/api/v1/docs": "docs.json",
  "/api/v1/openapi.json": "openapi.json",
};
// Rate limit of /api/: requests per window per client IP (draft-ietf-httpapi-ratelimit-headers).
export const RATE = { name: "api", limit: 120, windowSec: 60 };

// Seconds browsers and Cloudflare may keep a file.
function maxAge(path) {
  if (path.endsWith("latest.json") || path.endsWith("install.ps1")) return 60;
  const ext = extname(path);
  if ([".png", ".gif", ".jpg", ".jpeg", ".webp", ".ico", ".woff2"].includes(ext)) return 86400;
  if (ext === ".svg" || ext === ".css") return 3600;
  return 300;
}

/** The file for a URL path inside `root`, or null. Mirrors GitHub Pages: /x serves x.html or x/index.html. */
export function resolveFile(root, urlPath) {
  let p;
  try {
    p = decodeURIComponent(urlPath);
  } catch {
    return null;
  }
  if (p.includes("\0")) return null;
  const base = resolve(root);
  const full = normalize(join(base, p));
  if (full !== base && !full.startsWith(base + sep)) return null;
  const tries = p.endsWith("/") ? [join(full, "index.html")] : [full, `${full}.html`];
  for (const f of tries) {
    try {
      if (statSync(f).isFile()) return f;
    } catch {}
  }
  return null;
}

function isDir(root, urlPath) {
  try {
    const full = normalize(join(resolve(root), decodeURIComponent(urlPath)));
    return full.startsWith(resolve(root)) && statSync(join(full, "index.html")).isFile();
  } catch {
    return false;
  }
}

/** Whether the client prefers Markdown over HTML (agents send Accept: text/markdown). */
export function wantsMarkdown(accept = "") {
  const q = (type) => {
    for (const part of accept.split(",")) {
      const [t, ...params] = part.trim().split(";");
      if (t.trim().toLowerCase() !== type) continue;
      const qp = params.map((s) => s.trim()).find((s) => s.startsWith("q="));
      return qp ? Number(qp.slice(2)) || 0 : 1;
    }
    return -1;
  };
  const md = q("text/markdown");
  return md > 0 && md >= q("text/html");
}

/** The Markdown twin of an HTML file, if the site has one: index.html -> index.md. */
function twin(file) {
  if (!file.endsWith(".html")) return null;
  const md = file.slice(0, -5) + ".md";
  try {
    return statSync(md).isFile() ? md : null;
  } catch {
    return null;
  }
}

/** The page a Markdown copy belongs to: docs/cli.md -> /docs/cli.html, about.md -> /about, index.md -> /. */
function pageOf(root, file) {
  if (!file.endsWith(".md")) return null;
  try {
    if (!statSync(file.slice(0, -3) + ".html").isFile()) return null;
  } catch {
    return null;
  }
  const rel = file.slice(resolve(root).length, -3).split(sep).join("/");
  if (rel.endsWith("/index")) return rel.slice(0, -5);
  return rel.startsWith("/docs/") ? `${rel}.html` : rel;
}

/** Headers that keep a file that is not a page out of search results. */
function searchHeaders(root, file, site) {
  const page = pageOf(root, file);
  if (page) return { Link: `<${site}${page}>; rel="canonical"` };
  const ext = extname(file);
  if (file.endsWith("robots.txt") || ![".md", ".json", ".txt", ".ps1", ""].includes(ext)) return {};
  return { "X-Robots-Tag": "noindex" };
}

function sendFile(req, res, file, status, extra = {}, type) {
  const st = statSync(file);
  const etag = `W/"${st.size.toString(16)}-${Math.floor(st.mtimeMs).toString(16)}"`;
  const headers = {
    "Content-Type": type || TYPES[extname(file)] || "application/octet-stream",
    "Cache-Control": status === 200 ? `public, max-age=${maxAge(file)}` : "no-store",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "strict-origin-when-cross-origin",
    ...extra,
  };
  if (status === 200) {
    headers.ETag = etag;
    headers["Last-Modified"] = st.mtime.toUTCString();
    if (req.headers["if-none-match"] === etag) {
      res.writeHead(304, headers);
      return res.end();
    }
  }
  headers["Content-Length"] = st.size;
  res.writeHead(status, headers);
  if (req.method === "HEAD") return res.end();
  // The site is replaced on a deploy: a file that is gone now must not end the server.
  createReadStream(file)
    .on("error", () => res.destroy())
    .pipe(res);
}

/** The URL of a request, or null for one that is not a URL, such as `GET http://[`. Slashes in
 * front are one: `//host` in a redirect would name another site. */
function parseUrl(req) {
  try {
    const raw = req.url || "/";
    return new URL(raw.startsWith("/") ? `http://x${raw.replace(/^[/\\]+/, "/")}` : raw, "http://x");
  } catch {
    return null;
  }
}

const STATUS = { 404: "Not Found", 405: "Method Not Allowed", 429: "Too Many Requests" };

/** RFC 9457 problem details, with a stable `code` and a `resolution` hint for agents. */
function problem(req, res, status, code, detail, resolution, site, extra = {}) {
  const body = JSON.stringify({
    type: "about:blank",
    title: STATUS[status],
    status,
    detail,
    instance: parseUrl(req)?.pathname ?? "/",
    code,
    resolution,
    docs: `${site}/developers`,
  });
  res.writeHead(status, {
    "Content-Type": "application/problem+json; charset=utf-8",
    "Cache-Control": "no-store",
    "X-Content-Type-Options": "nosniff",
    Vary: "Accept",
    ...extra,
  });
  res.end(req.method === "HEAD" ? undefined : body);
}

/** A Markdown 404 for agents that send Accept: text/markdown. */
function markdown404(req, res, path, site) {
  const body = `# Page not found

There is no page at \`${path}\` on keeprun.app. It may have moved, or the link has a typo.

- [llms.txt](${site}/llms.txt): what Keeprun is, with links to every docs page in Markdown
- [Docs](${site}/docs/)
- [Sitemap](${site}/sitemap.xml)
`;
  res.writeHead(404, {
    "Content-Type": "text/markdown; charset=utf-8",
    "Cache-Control": "no-store",
    "X-Content-Type-Options": "nosniff",
    Vary: "Accept",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(req.method === "HEAD" ? undefined : body);
}

/** Whether the client asked for JSON rather than a page. */
const wantsJson = (accept = "") => /application\/(problem\+)?json/.test(accept) && !accept.includes("text/html");

/**
 * Fixed-window counter per client. Behind Cloudflare Tunnel every request comes from
 * cloudflared on 127.0.0.1, so the client is CF-Connecting-IP; the server binds to loopback
 * only, so nobody else can set that header.
 */
export function rateLimiter({ limit, windowSec }, now = () => Date.now()) {
  const seen = new Map();
  return (key) => {
    const t = now();
    if (seen.size > 10000) for (const [k, v] of seen) if (t >= v.reset) seen.delete(k);
    let e = seen.get(key);
    if (!e || t >= e.reset) seen.set(key, (e = { count: 0, reset: t + windowSec * 1000 }));
    e.count++;
    return { ok: e.count <= limit, remaining: Math.max(0, limit - e.count), resetSec: Math.max(1, Math.ceil((e.reset - t) / 1000)) };
  };
}

/**
 * `deprecations` retires /api/ routes: { "/api/v1/x": { deprecation: Date, sunset?: Date, link } }
 * adds Deprecation (RFC 9745), Sunset (RFC 8594) and Link rel="deprecation" to their responses.
 */
export function handler(root, site = "https://keeprun.app", { deprecations = {}, rate = RATE, now } = {}) {
  const limiter = rateLimiter(rate, now);
  return (req, res) => {
    const host = (req.headers.host || "").toLowerCase();
    const url = parseUrl(req);
    if (!url) {
      res.writeHead(400, { "Content-Type": "text/plain" });
      return res.end("Bad request");
    }
    if (host.startsWith("www.")) {
      res.writeHead(301, { Location: `${site}${url.pathname}${url.search}` });
      return res.end();
    }
    if (url.pathname === "/healthz") {
      res.writeHead(200, { "Content-Type": "text/plain", "Cache-Control": "no-store" });
      return res.end("ok");
    }
    const isApi = url.pathname === "/api" || url.pathname.startsWith("/api/");
    if (isApi) return api(req, res, url.pathname);
    if (req.method !== "GET" && req.method !== "HEAD") {
      if (wantsJson(req.headers.accept)) {
        return problem(req, res, 405, "method_not_allowed", `${req.method} is not supported here.`, "Use GET or HEAD.", site, { Allow: "GET, HEAD" });
      }
      res.writeHead(405, { Allow: "GET, HEAD", "Content-Type": "text/plain" });
      return res.end("Method not allowed");
    }
    // /docs -> /docs/, as GitHub Pages does, so relative links keep working.
    if (!url.pathname.endsWith("/") && !extname(url.pathname) && isDir(root, url.pathname)) {
      res.writeHead(301, { Location: `${url.pathname}/${url.search}` });
      return res.end();
    }
    const file = resolveFile(root, url.pathname);
    if (!file) {
      const accept = req.headers.accept || "";
      if (wantsJson(accept)) {
        return problem(req, res, 404, "not_found", `There is no page at ${url.pathname}.`, `See ${site}/llms.txt or ${site}/sitemap.xml for what exists.`, site);
      }
      if (wantsMarkdown(accept)) return markdown404(req, res, url.pathname, site);
      const page = resolveFile(root, "/404.html");
      if (page) return sendFile(req, res, page, 404, { Vary: "Accept" });
      res.writeHead(404, { "Content-Type": "text/plain" });
      return res.end("Not found");
    }
    const md = twin(file);
    if (md) {
      const mdUrl = `${site}${md.slice(resolve(root).length).split(sep).join("/")}`;
      const extra = { Vary: "Accept", Link: `<${mdUrl}>; rel="alternate"; type="text/markdown", <${site}/llms.txt>; rel="describedby"; type="text/plain", <${site}/.well-known/api-catalog>; rel="api-catalog"` };
      return sendFile(req, res, wantsMarkdown(req.headers.accept) ? md : file, 200, extra);
    }
    // RFC 9727: the catalog names itself with rel="api-catalog", for HEAD as well as GET.
    const catalog = url.pathname === "/.well-known/api-catalog" ? { Link: `<${site}/.well-known/api-catalog>; rel="api-catalog"` } : {};
    sendFile(req, res, file, 200, { ...searchHeaders(root, file, site), ...catalog }, WELL_KNOWN[url.pathname]);
  };

  function api(req, res, path) {
    const key = req.headers["cf-connecting-ip"] || req.socket.remoteAddress || "local";
    const r = limiter(key);
    const headers = {
      "RateLimit-Policy": `"${rate.name}";q=${rate.limit};w=${rate.windowSec}`,
      RateLimit: `"${rate.name}";r=${r.remaining};t=${r.resetSec}`,
      Link: `<${site}/api/v1/openapi.json>; rel="service-desc"; type="application/vnd.oai.openapi+json"`,
    };
    const dep = deprecations[path];
    if (dep) {
      headers.Deprecation = `@${Math.floor(dep.deprecation.getTime() / 1000)}`;
      if (dep.sunset) headers.Sunset = dep.sunset.toUTCString();
      headers.Link += `, <${dep.link}>; rel="deprecation"; type="text/html"`;
    }
    if (!r.ok) {
      return problem(req, res, 429, "rate_limit_exceeded", `More than ${rate.limit} requests in ${rate.windowSec} seconds.`, `Wait ${r.resetSec} seconds (Retry-After), then retry.`, site, { ...headers, "Retry-After": String(r.resetSec) });
    }
    if (req.method !== "GET" && req.method !== "HEAD") {
      return problem(req, res, 405, "method_not_allowed", `${req.method} is not supported: the API is read-only.`, "Use GET.", site, { ...headers, Allow: "GET, HEAD" });
    }
    const name = API[path];
    const file = name && join(resolve(root), "api", "v1", name);
    let exists = false;
    try {
      exists = !!file && statSync(file).isFile();
    } catch {}
    if (!exists) {
      if (path === "/api/v1/release") {
        return problem(req, res, 404, "no_release", "No Keeprun release has been published yet.", "Watch https://github.com/yobotn/keeprun/releases.", site, headers);
      }
      return problem(req, res, 404, "not_found", `There is no API endpoint at ${path}.`, `Endpoints: ${Object.keys(API).join(", ")}. See ${site}/api/v1/openapi.json.`, site, headers);
    }
    // no-cache: revalidate with the ETag, so a release shows up at once and every request counts.
    sendFile(req, res, file, 200, { ...headers, "Cache-Control": "no-cache", "Access-Control-Allow-Origin": "*", "X-Robots-Tag": "noindex" });
  }
}

// Run directly (node site-server.mjs) or by pm2, whose own wrapper is argv[1].
const self = fileURLToPath(import.meta.url);
const entry = process.env.pm_exec_path || process.argv[1];
if (entry && resolve(entry) === self) {
  const root = process.env.SITE_DIR || fileURLToPath(new URL("../_site", import.meta.url));
  const [h, p] = (process.env.BIND || "127.0.0.1:3000").split(":");
  createServer(handler(root)).listen(Number(p), h, () => console.log(`keeprun.app: ${root} on ${h}:${p}`));
}
