// pm2 config for keeprun.app on the yobotn server: /opt/keeprun/ecosystem.config.cjs
// Start or reload (as apps):  pm2 startOrReload /opt/keeprun/ecosystem.config.cjs && pm2 save
// Cloudflare Tunnel routes keeprun.app and www.keeprun.app to 127.0.0.1:3000.
module.exports = {
  apps: [
    {
      name: "keeprun-site",
      script: "/opt/keeprun/server/site-server.mjs",
      cwd: "/opt/keeprun",
      env: {
        BIND: "127.0.0.1:3000",
        SITE_DIR: "/opt/keeprun/site",
      },
      max_memory_restart: "200M",
    },
  ],
};
