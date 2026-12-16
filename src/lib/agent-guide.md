<!-- devstack:agent-guide — DevStack rewrites this file on every start. Put your own notes in another file. -->
# DevStack: guide for AI coding agents

This folder is a DevStack install: a Windows desktop app that runs Apache, PHP, MySQL, Redis, Node and Mailpit for local projects.
Use this guide when the user asks you to set up, run or debug a project here.

- DevStack folder: `{{DEVSTACK_DIR}}`
- Projects folder (www): `{{WWW_DIR}}`. Each folder directly inside it is one project (one site).

## Folder layout

| Path | What it holds |
|---|---|
| `bin/php/php-<x.y.z>/php.exe` | PHP versions. The active one is on the user PATH. |
| `bin/mysql/mysql-<x.y.z>/bin/mysql.exe` | MySQL client. The port is `port=` in that version's `my.ini` (default 3306). |
| `bin/apache/apache-<x.y.z>/` | Apache. |
| `bin/node/node-v<x.y.z>/` | Node versions (`node.exe`, `npm.cmd`). `bin/node/current` points to the active one. |
| `bin/tools/` | `mkcert.exe` and other helpers. |
| `logs/` | DevStack logs (`devstack-app.log`). Apache logs are in `bin/apache/apache-<x>/logs/`. |

List the folders to see which versions are installed. Do not assume a version exists.

## Rules

- Do not write Apache vhosts, hosts-file entries or php.ini by hand. DevStack owns these blocks and regenerates them:
  `# --- DEVSTACK SITES ---` in `httpd-vhosts.conf`, `# --- DEVSTACK HOSTS ---` in the hosts file, `; --- DEVSTACK CA CONFIG ---` in php.ini.
  Describe sites in a `devstack.json` instead (below) and import it through the control API.
- Do not start or kill `httpd.exe`, `mysqld.exe`, `php-cgi.exe` or `redis-server.exe` yourself. Use the control API.
- MySQL: user `root`, empty password, host `127.0.0.1`. Always pass `--no-defaults` to `mysql.exe`.
- Use `.test` domains. `.dev`, `.app` and other HSTS-preloaded TLDs need HTTPS.
- Do not put passwords or API keys in `devstack.json`; it is meant to be committed.

## Control API

While DevStack runs with **Settings → Allow AI agents to control DevStack** on, `{{DEVSTACK_DIR}}\agent-api.json` holds `url` and `token`.
If the file is missing, ask the user once to turn that setting on (Vietnamese UI: **Cho phép AI Agent điều khiển DevStack**), then continue.

If a call cannot connect, DevStack is closed: ask the user to open it, then read the file again (the token changes on every start).

Every call needs `Authorization: Bearer <token>`. Bodies are JSON. Calls wait until the work is done (installs can take minutes). Errors return `{"error": "..."}`.

| Call | Body | Does |
|---|---|---|
| `GET /status` | | Installed, active and installable versions; service status and ports; managed sites |
| `POST /install` | `{"kind": "php", "version": "8.3.30"}` | Installs `php`, `node`, `mysql` or `apache`. Pick `version` from `available` in `/status` (Node: any `x.y.z` on nodejs.org) |
| `POST /services/start` | `{"service": "mysql"}` | Starts `apache`, `mysql`, `redis` or `mail`. Already running = no change |
| `POST /services/restart` | `{"service": "apache"}` | Restarts a service |
| `POST /import` | `{"path": "D:\\devstack\\www\\shop-api\\devstack.json"}` | Shows the import confirmation in DevStack; returns `{"applied": true}` once the user accepts |

PowerShell:

```powershell
$api = Get-Content "{{DEVSTACK_DIR}}\agent-api.json" | ConvertFrom-Json
$h = @{ Authorization = "Bearer $($api.token)" }
Invoke-RestMethod "$($api.url)/status" -Headers $h
Invoke-RestMethod "$($api.url)/services/start" -Method Post -Headers $h -ContentType 'application/json' -Body '{"service":"mysql"}' -TimeoutSec 900
```

## Set up a project

1. **Get the code.** Clone each repository into its own folder in www, for example `{{WWW_DIR}}\shop-api`. The folder name becomes the site key.
2. **Pick versions.** Read `composer.json` (`require.php`) and `.nvmrc` / `package.json` (`engines.node`). Call `GET /status`. If no installed version matches, install one with `POST /install`.
3. **Start services:** `POST /services/start` for `mysql` (and `redis` / `mail` if the project uses them). Apache starts with the import.
4. **Install dependencies** with the chosen versions first on PATH, for example in PowerShell:
   ```powershell
   $env:Path = "{{DEVSTACK_DIR}}\bin\php\php-8.3.30;{{DEVSTACK_DIR}}\bin\node\node-v22.12.0;$env:Path"
   composer install
   npm install
   ```
   DevStack does not ship Composer. If `composer` is not found, download it once to `bin\tools` and run it with the chosen PHP:
   ```powershell
   Invoke-WebRequest https://getcomposer.org/download/latest-stable/composer.phar -OutFile "{{DEVSTACK_DIR}}\bin\tools\composer.phar"
   php "{{DEVSTACK_DIR}}\bin\tools\composer.phar" install
   ```
5. **Create the database:**
   ```powershell
   & "{{DEVSTACK_DIR}}\bin\mysql\mysql-8.0.45\bin\mysql.exe" --no-defaults -h 127.0.0.1 -P 3306 -u root -e "CREATE DATABASE IF NOT EXISTS shop CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
   ```
   Use the active MySQL version and port from `GET /status`.
6. **Configure the app.** Copy `.env.example` to `.env`. Set `DB_HOST=127.0.0.1`, `DB_PORT=<port>`, `DB_USERNAME=root`, `DB_PASSWORD=` (empty), and `APP_URL` to the site domain. Mail goes to Mailpit: SMTP and web ports are in `/status` (`mail`). Then run the project's own steps (`php artisan key:generate`, `php artisan migrate`, …).
7. **Describe the sites** in `devstack.json` (format below). Save it inside a project folder or a workspace folder in www, for example `{{WWW_DIR}}\shop-api\devstack.json`.
8. **Import it:** `POST /import` with the full path. Tell the user a confirmation is waiting in DevStack. After they accept, DevStack writes the Apache vhosts and hosts entries, and restarts Apache if it is running. If `applied` is false, tell the user and stop.
9. **Verify:** `curl.exe -sI http://shop.test/` should return an HTTP status from the app, not a connection error. If Apache is not running, `POST /services/start` with `apache`.

## devstack.json

```json
{
  "devstack": 1,
  "name": "shop",
  "group": "shop",
  "sites": {
    "shop-api": {
      "type": "laravel",
      "docRoot": "public",
      "domain": "api.shop.test",
      "phpVersion": "8.3.30",
      "ssl": false
    },
    "shop-web": {
      "type": "proxy",
      "proxyPort": 5174,
      "domain": "shop.test",
      "nodeVersion": "22.12.0",
      "order": 1,
      "processes": [
        { "name": "queue", "command": "php artisan queue:work", "autoRestart": true }
      ]
    }
  }
}
```

Keys in `sites` are folder names in www (case-insensitive). Fields, all optional:

| Field | Meaning | Default |
|---|---|---|
| `type` | `php` (plain PHP), `laravel` (PHP with front controller), `proxy` (Apache forwards to a dev server such as Vite) | `php` |
| `docRoot` | Document root inside the project folder, e.g. `public`. No `..`. Not used by `proxy`. | project root |
| `domain` | Main host name | `<folder>.test` |
| `aliases` | Extra host names, array of strings | `[]` |
| `ssl` / `httpsRedirect` | Serve HTTPS with a local certificate / redirect HTTP to HTTPS | `false` |
| `phpVersion` | e.g. `8.3.30`; empty = the active PHP | `""` |
| `phpMode` | `fcgi` (own php-cgi pool per site) or `module` | `fcgi` |
| `fcgiProcesses` | php-cgi processes for this site, 1–10 | `4` |
| `proxyPort` | Port of the dev server for `proxy` sites. DevStack runs `npm run dev -- --port <port>` itself. Avoid 9000, 9001 and 9300+. | `5173` |
| `nodeVersion` | e.g. `22.12.0`; empty = the active Node | `""` |
| `order` | Start order inside the group | `0` |
| `processes` | Extra long-running commands: `name` (unique, not `vite`), `command`, optional `cwd` (sub-folder of the project), `autoRestart` | `[]` |
| `env` | `KEY=value` lines for the processes. Keep secrets out. | `""` |

## When something fails

- Read `logs/devstack-app.log` and the Apache `logs/error_log` of the active Apache version.
- Port in use, PHP extension missing, certificate errors: the DevStack **Guide** page has a checklist and fixes. Point the user to it instead of patching config files.
