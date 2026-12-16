# DevStack

<p align="center">
  <img src="src-tauri/icons/icon.png" alt="DevStack Icon" width="120">
</p>

<p align="center">
  Desktop local development environment for Windows, built with Tauri v2 + React.
</p>

<p align="center">
  <a href="https://holdon1996.github.io/dev-stack/">
    <img src="https://img.shields.io/badge/Live%20Site-GitHub%20Pages-0f766e?style=for-the-badge" alt="Live Site">
  </a>
  <a href="https://github.com/holdon1996/dev-stack/releases/latest">
    <img src="https://img.shields.io/badge/Download-Latest%20Release-00c853?style=for-the-badge" alt="Download Latest Release">
  </a>
  <a href="https://github.com/holdon1996/dev-stack#quick-start">
    <img src="https://img.shields.io/badge/How%20to%20Install-Quick%20Start-1f6feb?style=for-the-badge" alt="How to Install">
  </a>
  <a href="https://github.com/holdon1996/dev-stack/releases">
    <img src="https://img.shields.io/badge/See-All%20Releases-f5a623?style=for-the-badge" alt="See All Releases">
  </a>
</p>

<p align="center">
  <a href="https://github.com/holdon1996/dev-stack/releases">
    <img src="https://img.shields.io/github/v/release/holdon1996/dev-stack?display_name=tag&style=for-the-badge" alt="Release">
  </a>
  <a href="https://github.com/holdon1996/dev-stack/actions/workflows/release.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/holdon1996/dev-stack/release.yml?style=for-the-badge&label=release" alt="Release Workflow">
  </a>
  <a href="https://github.com/holdon1996/dev-stack/stargazers">
    <img src="https://img.shields.io/github/stars/holdon1996/dev-stack?style=for-the-badge" alt="Stars">
  </a>
  <a href="https://github.com/holdon1996/dev-stack/network/members">
    <img src="https://img.shields.io/github/forks/holdon1996/dev-stack?style=for-the-badge" alt="Forks">
  </a>
  <a href="https://github.com/holdon1996/dev-stack/issues">
    <img src="https://img.shields.io/github/issues/holdon1996/dev-stack?style=for-the-badge" alt="Issues">
  </a>
</p>

## Overview

DevStack is a desktop tool for managing a local PHP / Apache / MySQL development stack on Windows with a fast native Rust backend.

Live project page: https://holdon1996.github.io/dev-stack/

It is built for developers who want a local stack manager without juggling multiple tools, shell scripts, or a full VM / container setup.

It focuses on:

- managing Apache, MySQL, PHP, Redis, and project services in one UI
- switching installed runtime versions without a heavy VM or container workflow
- handling virtual hosts, local sites, ports, logs, and quick config from one app
- shipping as a native Windows desktop app with tray support and auto-update support

## What You Can Do

- Start, stop, and monitor local services from one place
- Switch PHP and Apache versions for different projects
- Manage MySQL instances and run quick queries
- Create and manage local sites and virtual hosts
- Review Apache, MySQL, PHP, and Redis logs in the app
- Configure startup behavior, ports, paths, editor, and updates
- Keep the app updated through packaged releases

## Main Sections

- `Services`: start, stop, monitor, and auto-start managed services
- `Guide`: first-run checklist with live checks and one-click fixes, step-by-step recipes, troubleshooting
- `Sites`: create and manage local virtual hosts and project folders
- `Domains`: domains, aliases, HTTPS (mkcert) and the hosts file; import / export a project's `devstack.json`
- `Apache`: install and switch Apache builds
- `Database`: manage MySQL versions and run quick queries
- `PHP`: install, switch, and patch PHP runtimes
- `Tunnels`: expose local services through supported tunnel providers
- `Quick Config`: shortcut actions for common setup tasks
- `Settings`: paths, ports, startup behavior, editor, and updates

## Quick Start

- Download the latest packaged build from [Releases](https://github.com/holdon1996/dev-stack/releases/latest)
- Run the `.exe` installer and install into a short folder without spaces, for example `C:\devstack`. That folder holds the binaries (`bin`) and your projects (`www`); avoid `Program Files` and `AppData`.
- Launch DevStack (it asks for Administrator rights: needed for the hosts file, HTTPS certificates and stopping services)
- Open the `Guide` page and fix every red item of the checklist (Apache, PHP, MySQL, Visual C++ runtime, ports, HTTPS CA). Each row has a Fix button.
- Follow a recipe from the Guide: multi-repo Laravel + Vue project, Vite frontend, webhooks through a Cloudflare tunnel, database import

## Team Setup With `devstack.json`

A project can ship its DevStack site settings in a `devstack.json` (domains, HTTPS, Vite ports, PHP FastCGI pool size, groups, queue / scheduler processes). Put it in the workspace next to the repositories (it is found up to two folder levels below `www`).

- Teammates clone the repositories into `www`, open `Projects` > `Project config (devstack.json)` and press `Import`: every listed project is configured in one apply. The confirmation lists the processes the file defines before anything is saved.
- After changing site settings, use `Export devstack.json` and commit the file.
- Machine-specific values (FastCGI port blocks, install paths) are never written to the file.

## Set Up Projects With An AI Agent

On every start DevStack writes `AGENTS.md` to its install folder, plus a `CLAUDE.md` that imports it. The guide tells an AI coding agent (Claude Code, Codex, Cursor, …) where PHP, MySQL and Node live, how to install dependencies and create the database, and how to describe the sites in a `devstack.json`.

- Turn on `Settings` > `Allow AI agents to control DevStack` (off by default). While it is on, DevStack listens on `127.0.0.1` at a random port and writes the address and a token to `agent-api.json` in its folder; the token changes on every start. The agent can then install PHP / Node / MySQL / Apache versions, start services and import `devstack.json` without you opening those pages.
- Open the agent in the DevStack folder, or in a project under `www` (Claude Code also reads `CLAUDE.md` from parent folders), and ask it to set up the project.
- The `Guide` page has these steps and a ready-to-copy request for the agent (`Set up a project with an AI agent`).
- The agent never writes vhosts or the hosts file. Importing `devstack.json` still shows the usual confirmation in DevStack, so you see the domains and the commands the file will run before anything is applied.
- Requests from a browser (any `Origin` header) or for another `Host` are refused. Every agent action is shown as a notification and written to `logs/devstack-app.log`.
- DevStack refreshes only its own `AGENTS.md`. If you replace that file or write your own `CLAUDE.md`, DevStack leaves it alone.

When something fails, `logs/devstack-app.log` in the DevStack folder keeps the app errors; send it with the Apache tab of the `Logs` page when asking for help.

## Screenshots

<p align="center">
  <a href="https://raw.githubusercontent.com/holdon1996/dev-stack/main/docs/screenshots/services.png">
    <img src="docs/screenshots/services.png" alt="DevStack Services" width="48%">
  </a>
  <a href="https://raw.githubusercontent.com/holdon1996/dev-stack/main/docs/screenshots/sites.png">
    <img src="docs/screenshots/sites.png" alt="DevStack Sites" width="48%">
  </a>
</p>

<p align="center">
  <a href="https://raw.githubusercontent.com/holdon1996/dev-stack/main/docs/screenshots/php.png">
    <img src="docs/screenshots/php.png" alt="DevStack PHP" width="48%">
  </a>
  <a href="https://raw.githubusercontent.com/holdon1996/dev-stack/main/docs/screenshots/settings.png">
    <img src="docs/screenshots/settings.png" alt="DevStack Settings" width="48%">
  </a>
</p>

- `Services`: manage running services, ports, versions, and quick actions
- `Sites`: create and manage local domains and project folders
- `PHP`: switch runtimes and inspect installed versions
- `Settings`: configure paths, startup behavior, ports, and updates

## Who This README Is For

- If you only want to install and use DevStack, the sections above are enough
- If you want to build, debug, or release the app, see the development notes below

<details>
<summary><strong>Development Notes</strong></summary>

## Development

### Prerequisites

- Node.js 20+
- Rust stable
- Windows

### Run In Development

```powershell
npm install
npm run tauri dev
```

### Build A Release

```powershell
npm run tauri build
```

### Tech Stack

- Tauri v2
- React 19
- Zustand
- Tailwind CSS
- Rust

### Project Structure

```text
src/                 React UI, state slices, hooks
src-tauri/           Rust commands, Tauri config, bundling
src/store/           Zustand slices for app domains
scripts/             Local helper scripts for release and versioning
.github/workflows/   Release automation
```

### Release And Auto Update Notes

Release signing and updater flow are already wired into the app.

- Release workflow: [.github/workflows/release.yml](/f:/dev-stack/.github/workflows/release.yml)
- Local updater env helper: [scripts/set-updater-env.ps1](/f:/dev-stack/scripts/set-updater-env.ps1)

If this repository is private, GitHub-hosted updater assets will not be publicly downloadable by end users. With the current updater URL strategy, the repository should stay public or use a separate update endpoint.

### Recommended Setup

- VS Code
- Tauri extension
- rust-analyzer

</details>

## Star History

<p align="center">
  <a href="https://star-history.com/#holdon1996/dev-stack&Date">
    <img src="https://api.star-history.com/svg?repos=holdon1996/dev-stack&type=Date" alt="Star History Chart">
  </a>
</p>

## Support

- Report bugs or request features: https://github.com/holdon1996/dev-stack/issues
- Download packaged builds: https://github.com/holdon1996/dev-stack/releases

### Donate

If DevStack is useful in your workflow, you can support the project here:

<p align="center">
  <img src="qr-donate.png" alt="Donate QR Code" width="260">
</p>
