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

function sendFile(req, res, file, status, extra = {}) {
  const st = statSync(file);
  const etag = `W/"${st.size.toString(16)}-${Math.floor(st.mtimeMs).toString(16)}"`;
  const headers = {
    "Content-Type": TYPES[extname(file)] || "application/octet-stream",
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
  createReadStream(file).pipe(res);
}

export function handler(root, site = "https://keeprun.app") {
  return (req, res) => {
    const host = (req.headers.host || "").toLowerCase();
    const url = new URL(req.url || "/", "http://x");
    if (host.startsWith("www.")) {
      res.writeHead(301, { Location: `${site}${url.pathname}${url.search}` });
      return res.end();
    }
    if (url.pathname === "/healthz") {
      res.writeHead(200, { "Content-Type": "text/plain", "Cache-Control": "no-store" });
      return res.end("ok");
    }
    if (req.method !== "GET" && req.method !== "HEAD") {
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
      if (accept.includes("application/json") && !accept.includes("text/html")) {
        const body = JSON.stringify({ error: "Not found", path: url.pathname });
        res.writeHead(404, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
        return res.end(req.method === "HEAD" ? undefined : body);
      }
      const page = resolveFile(root, "/404.html");
      if (page) return sendFile(req, res, page, 404);
      res.writeHead(404, { "Content-Type": "text/plain" });
      return res.end("Not found");
    }
    const md = twin(file);
    if (md) {
      const mdUrl = `${site}${md.slice(resolve(root).length).split(sep).join("/")}`;
      const extra = { Vary: "Accept", Link: `<${mdUrl}>; rel="alternate"; type="text/markdown", <${site}/llms.txt>; rel="describedby"; type="text/plain"` };
      return sendFile(req, res, wantsMarkdown(req.headers.accept) ? md : file, 200, extra);
    }
    sendFile(req, res, file, 200);
  };
}

// Run directly (node site-server.mjs) or by pm2, whose own wrapper is argv[1].
const self = fileURLToPath(import.meta.url);
const entry = process.env.pm_exec_path || process.argv[1];
if (entry && resolve(entry) === self) {
  const root = process.env.SITE_DIR || fileURLToPath(new URL("../_site", import.meta.url));
  const [h, p] = (process.env.BIND || "127.0.0.1:3000").split(":");
  createServer(handler(root)).listen(Number(p), h, () => console.log(`keeprun.app: ${root} on ${h}:${p}`));
}
