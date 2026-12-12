# keeprun.app on the yobotn server

The website runs on the yobotn server (DigitalOcean), next to RigSweep, the same way: Cloudflare
Tunnel in front, no open web ports, pm2 as the user `apps`. Server setup, the tunnel and pm2 are
described in RigSweep's `server/deploy/README.md`.

```
visitor -HTTPS-> Cloudflare -> tunnel (cloudflared) -> 127.0.0.1:3000  keeprun-site (pm2, user apps)
                                                         static files from /opt/keeprun/site
```

`site-server.mjs` uses Node's own modules only, so a deploy copies files and reloads pm2. Compared
with GitHub Pages it sends real 404s, Markdown to clients that ask for `text/markdown`,
`install.ps1` as text, cache headers per kind of file, `Link` headers to each page's Markdown
copy and `llms.txt`, and redirects `www` to the apex. It also serves the read-only public API under `/api/v1/`
(`site/api-v1.openapi.json`) with `RateLimit-Policy`/`RateLimit` fields, 120 requests a minute per
`CF-Connecting-IP`, and RFC 9457 problem+json errors, and Markdown 404s to `text/markdown` clients. GitHub Pages was turned off on
2026-12-12. Installers and the files the desktop
updater downloads stay on GitHub Releases; `latest.json` is part of the site build.

| Path | What |
| --- | --- |
| `/opt/keeprun/site` | the built site (`_site`) |
| `/opt/keeprun/server/site-server.mjs` | the server |
| `/opt/keeprun/ecosystem.config.cjs` | pm2 config: `keeprun-site`, `BIND=127.0.0.1:3000` |

## Deploy

Every push to `main` that touches the site, and every published release, runs
`.github/workflows/pages.yml`: it builds and tests the site and the server, then copies both
with rsync and reloads pm2. Repository settings, Secrets and variables, Actions:

| Name | Kind | Value |
| --- | --- | --- |
| `DEPLOY_HOST` | secret | the server address |
| `DEPLOY_USER` | secret | `apps` |
| `DEPLOY_SSH_KEY` | secret | a key pair made for this repository only; its `.pub` is in `/home/apps/.ssh/authorized_keys` (comment `keeprun-deploy`) |
| `DEPLOY_KNOWN_HOSTS` | secret | `ssh-keyscan` of the server |
| `DEPLOY_ENABLED` | variable | `true` |

Run it locally: `node scripts/build-site.mjs && node server/site-server.mjs`, then open
http://127.0.0.1:3000. Tests: `node --test server/site-server.test.mjs`.

## Runbooks

- **Down:** on the server, `sudo -iu apps pm2 ls`, `sudo -iu apps pm2 logs keeprun-site`,
  `sudo -iu apps pm2 restart keeprun-site`. If every yobotn site is down, check
  `systemctl status cloudflared`.
- **Rotate the deploy key:** make a new pair, add the `.pub` to `authorized_keys`, replace
  `DEPLOY_SSH_KEY`, then remove the old `keeprun-deploy` line.
