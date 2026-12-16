// Local control API for AI coding agents (Settings → "Allow AI agents to control DevStack").
// Rust (agent_api.rs) checks every request; this slice runs the same store actions as the
// buttons, so every existing check (httpd -t, port conflicts, import confirmation) still applies.
import { getDevDir, getWwwDir } from '../lib/paths';

const SERVICE_TYPES = { apache: 'web', mysql: 'db', redis: 'cache', mail: 'mail' };
const RUNTIMES = {
    php: { list: 'phpVersions', refresh: 'fetchPhpVersions', install: 'installPhpVersion' },
    node: { list: 'nodeVersions', refresh: 'scanInstalledNode', install: 'installNodeVersion' },
    mysql: { list: 'mysqlVersions', refresh: 'fetchMysqlVersions', install: 'installMysqlVersion' },
    apache: { list: 'apacheVersions', refresh: 'fetchApacheVersions', install: 'installApacheVersion' },
};

const fail = (status, message) => Object.assign(new Error(message), { status });

const versionSummary = (list = []) => ({
    installed: list.filter(v => v.installed).map(v => v.version),
    active: list.find(v => v.active && v.installed)?.version || null,
});

let unlisten = null;
// Calls run one after another: two overlapping starts (React StrictMode runs initApp twice
// in dev) would register two listeners and answer every request twice.
let syncing = Promise.resolve();

export const createAgentApiSlice = (set, get) => ({
    agentApiUrl: '',

    /** Starts or stops the API to match `settings.agentApi`. Each start gets a new token. */
    syncAgentApi: () => (syncing = syncing.then(() => get()._syncAgentApi()).catch(e => console.error('agent API sync failed:', e))),

    _syncAgentApi: async () => {
        const { invoke } = await import('@tauri-apps/api/core');
        if (!get().settings.agentApi) {
            unlisten?.();
            unlisten = null;
            await invoke('agent_api_stop').catch(() => {});
            set({ agentApiUrl: '' });
            return;
        }
        try {
            if (!unlisten) {
                const { listen } = await import('@tauri-apps/api/event');
                unlisten = await listen('agent-request', (event) => get()._answerAgent(event.payload));
            }
            const token = Array.from(crypto.getRandomValues(new Uint8Array(32)), b => b.toString(16).padStart(2, '0')).join('');
            const url = await invoke('agent_api_start', { dir: getDevDir(get()), token });
            set({ agentApiUrl: url });
        } catch (e) {
            set({ agentApiUrl: '' });
            get().showToast(get().t('agentApiStartFailed', { error: `${e}` }), 'danger');
        }
    },

    toggleAgentApi: async () => {
        set(s => ({ settings: { ...s.settings, agentApi: !s.settings.agentApi } }));
        await get().syncAgentApi();
    },

    _answerAgent: async ({ id, action, args }) => {
        const { invoke } = await import('@tauri-apps/api/core');
        let status = 200;
        let body;
        try {
            body = await get()._runAgentAction(action, args || {});
        } catch (e) {
            status = e?.status || 500;
            body = { error: e?.message || `${e}` };
        }
        await invoke('agent_api_respond', { id, status, body }).catch(e => console.error('agent_api_respond failed:', e));
    },

    _runAgentAction: async (action, args) => {
        const { t, showToast, recordAppIssue } = get();
        if (action !== 'status') {
            const what = [action, args.kind, args.version, args.service, args.path].filter(Boolean).join(' ');
            showToast(t('agentApiAction', { action: what }), 'info');
            recordAppIssue(`AI agent: ${what}`, 'info', { fileOnly: true });
        }

        if (action === 'status') {
            await Promise.allSettled(Object.values(RUNTIMES).map(r => get()[r.refresh]()));
            await Promise.all([get().checkServicesRunning(), get().scanSites()]);
            const st = get();
            const services = Object.fromEntries(Object.entries(SERVICE_TYPES).map(([name, type]) => {
                const svc = st.services.find(s => s.type === type);
                return [name, { status: svc?.status || 'unknown', port: svc?.port || null }];
            }));
            return {
                devstackDir: getDevDir(st).replace(/\//g, '\\'),
                wwwDir: getWwwDir(st).replace(/\//g, '\\'),
                php: { ...versionSummary(st.phpVersions), available: st.phpVersions.filter(v => !v.installed).map(v => v.version) },
                node: { ...versionSummary(st.nodeVersions), available: 'any version published on nodejs.org, e.g. 22.12.0' },
                mysql: { ...versionSummary(st.mysqlVersions), available: st.mysqlVersions.filter(v => !v.installed).map(v => v.version) },
                apache: { ...versionSummary(st.apacheVersions), available: st.apacheVersions.filter(v => !v.installed).map(v => v.version) },
                services,
                mail: { smtpPort: st.settings.mailSmtpPort, webPort: st.settings.mailUiPort },
                sites: st._managedSites().map(({ key, cfg }) => ({
                    folder: key,
                    type: cfg.type,
                    url: `${cfg.ssl ? 'https' : 'http'}://${cfg.domain}`,
                    phpVersion: cfg.phpVersion || null,
                })),
            };
        }

        if (action === 'install') {
            const runtime = RUNTIMES[args.kind];
            if (!runtime) throw fail(400, 'kind must be php, node, mysql or apache');
            const version = `${args.version || ''}`.trim().replace(/^v/i, '');
            if (!/^\d+\.\d+\.\d+$/.test(version)) throw fail(400, 'version must be x.y.z, e.g. 8.3.30');
            await get()[runtime.refresh]?.();
            const find = () => get()[runtime.list].find(v => v.version === version);
            if (find()?.installed) return { kind: args.kind, version, installed: true };
            if (args.kind !== 'node' && !find()) throw fail(404, `${args.kind} ${version} is not available; see "available" in GET /status`);
            await get()[runtime.install](version);
            if (args.kind === 'node') await get().scanInstalledNode();
            if (!find()?.installed) throw fail(500, `installing ${args.kind} ${version} failed; see the ${args.kind} page in DevStack`);
            return { kind: args.kind, version, installed: true };
        }

        if (action === 'start' || action === 'restart') {
            const type = SERVICE_TYPES[args.service];
            if (!type) throw fail(400, 'service must be apache, mysql, redis or mail');
            await get().checkServicesRunning();
            const current = () => get().services.find(s => s.type === type);
            if (action === 'start' && current()?.status === 'running') {
                return { service: args.service, status: 'running', port: current().port };
            }
            await get().toggleService(current().id, action);
            // Apache returns while its child process is still coming up: wait for the port.
            await get()._pollUntilStable(current().id, 'running');
            if (current()?.status !== 'running') throw fail(500, `${args.service} is not running; see the Logs page in DevStack`);
            return { service: args.service, status: 'running', port: current().port };
        }

        if (action === 'import') {
            const path = `${args.path || ''}`.trim();
            if (!/(^|[\\/])devstack\.json$/i.test(path)) throw fail(400, 'path must be the full path of a devstack.json file');
            const applied = await get().importProjectManifest(path);
            return applied
                ? { applied: true, sites: get()._managedSites().map(s => s.key) }
                : { applied: false, reason: 'the user cancelled, the file is invalid, or no listed folder exists in www; see DevStack' };
        }

        throw fail(404, 'unknown action');
    },
});
