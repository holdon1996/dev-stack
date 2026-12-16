import { getApacheDir, getDevDir, getMailpitExe, getMysqlDir, getWwwDir } from '../lib/paths';

const getVersionFromServicePath = (path, prefix) => {
    const normalized = (path || '').replace(/\\/g, '/');
    const match = normalized.match(new RegExp(`/${prefix}-(\\d+(?:\\.\\d+)+)(?:/|$)`, 'i'));
    return match?.[1] || null;
};

/** Same length and every row shallow-equal (ignoring `skip` keys). */
const sameRows = (a, b, skip = []) => a === b || (a.length === b.length && a.every((row, i) => {
    const other = b[i];
    if (row === other) return true;
    const keys = Object.keys(row).filter(k => !skip.includes(k));
    return keys.length === Object.keys(other).filter(k => !skip.includes(k)).length && keys.every(k => row[k] === other[k]);
}));

// Services with an action in progress (see `_withService`).
const busyServices = new Set();

export const createServiceSlice = (set, get) => ({
    services: [
        { id: 1, name: 'Apache (DevStack)', type: 'web', version: '—', port: 80, status: 'stopped', pid: null, memory: '—' },
        { id: 2, name: 'MySQL (DevStack)', type: 'db', version: '—', port: 3306, status: 'stopped', pid: null, memory: '—' },
        { id: 3, name: 'PHP (DevStack)', type: 'php', version: '—', port: 0, status: 'stopped', pid: null, memory: '—' },
        { id: 4, name: 'Redis (DevStack)', type: 'cache', version: '-', port: 6379, status: 'stopped', pid: null, memory: '—' },
        { id: 5, name: 'Mailpit (DevStack)', type: 'mail', version: '—', port: 1025, status: 'stopped', pid: null, memory: '—' },
        { id: 6, name: 'MinIO (DevStack)', type: 'storage', version: '—', port: 9000, status: 'stopped', pid: null, memory: '—' },
    ],

    logs: { apache: [], mysql: [], php: [], redis: [], mail: [], storage: [] },
    currentLog: 'apache',
    portConflicts: {},
    _lastServiceCheck: 0,

    _resetPersistedForFreshInstall: (baseDir) => {
        const normalizedBaseDir = baseDir.replace(/\\/g, '/').replace(/\/+$/, '');
        const rootPath = `${normalizedBaseDir}/www`;

        try {
            localStorage.clear();
            sessionStorage.clear();
        } catch (e) {
            console.error('failed to clear persisted storage:', e);
        }

        set(state => ({
            settings: {
                rootPath,
                devStackDir: normalizedBaseDir,
                autoStart: true,
                startOnBoot: false,
                port80: 80,
                portMySQL: 3306,
                mailProvider: 'mailpit',
                mailHost: '127.0.0.1',
                mailSmtpPort: 1025,
                mailUiPort: 8025,
                trayIcon: true,
                editorPath: '',
                installPathInitialized: true,
                installBaseDir: normalizedBaseDir,
            },
            sites: [],
            databases: [],
            logs: { apache: [], mysql: [], php: [], redis: [], mail: [] },
            portConflicts: {},
            apacheVersions: state.apacheVersions.map(v => ({ ...v, installed: false, active: false, installing: false, progress: 0 })),
            mysqlVersions: state.mysqlVersions.map(v => ({ ...v, installed: false, active: false, installing: false, progress: 0 })),
            phpVersions: state.phpVersions.map(v => ({ ...v, installed: false, active: false, installing: false, progress: 0 })),
            services: state.services.map(svc => ({ ...svc, version: '—', status: 'stopped', pid: null, memory: '—', path: '', portConflict: false })),
        }));
    },

    switchLog: (id) => {
        get().stopStreamingLogs?.();
        set({ currentLog: id });
        get().streamServiceLogs?.(id);
    },
    clearLog: () => set(s => ({
        logs: { ...s.logs, [s.currentLog]: [] },
        ...(s.currentLog === 'storage' ? { procLogs: { ...s.procLogs, minio: [] } } : {}),
    })),

    startMailpit: async () => {
        const settings = get().settings;
        const mailpitExe = getMailpitExe(get());
        const host = settings.mailHost || '127.0.0.1';
        const smtpPort = parseInt(settings.mailSmtpPort || 1025, 10);
        const uiPort = parseInt(settings.mailUiPort || 8025, 10);

        try {
            const { invoke } = await import('@tauri-apps/api/core');
            const installed = await invoke('path_exists', { path: mailpitExe });
            if (!installed) {
                get().showToast(get().t('mailpitInstallFirst'), 'warn');
                return false;
            }

            const ok = await invoke('start_detached_process', {
                executable: mailpitExe,
                args: [`--smtp=${host}:${smtpPort}`, `--listen=${host}:${uiPort}`],
            });
            return !!ok;
        } catch (e) {
            console.error('startMailpit failed:', e);
            get().showToast(get().t('mailpitStartFailed', { error: `${e}` }), 'danger');
            return false;
        }
    },

    /** Whether a service has binaries to start; Start All skips the rest instead of warning about each. */
    _serviceInstalled: async (svc) => {
        const { invoke } = await import('@tauri-apps/api/core');
        switch (svc.type) {
            case 'web': return get().apacheVersions.some(v => v.installed);
            case 'db': return get().mysqlVersions.some(v => v.installed);
            case 'cache': return !!(await get().resolveRedis());
            case 'mail': return invoke('path_exists', { path: getMailpitExe(get()) }).catch(() => false);
            case 'storage': return invoke('path_exists', { path: get().minioPaths().exe }).catch(() => false);
            default: return true;
        }
    },

    /** 'start' / 'stop' while Start All / Stop All runs (their buttons are disabled). */
    bulkAction: null,

    startAll: async () => {
        if (get().bulkAction) return;
        set({ bulkAction: 'start' });
        get().showToast(get().t('startingAllServices'), 'info');
        try {
            // In parallel, like the auto-start: one slow or crashing service no longer holds
            // up the others. Services the user runs externally are left alone.
            const starts = [];
            for (const svc of get().services) {
                if (svc.type === 'php' || svc.status === 'running' || svc.status === 'starting' || svc.useExternal) continue;
                if (await get()._serviceInstalled(svc)) starts.push({ name: svc.name, promise: get().toggleService(svc.id) });
            }
            await get()._reportBulkStart(starts);
        } finally {
            set({ bulkAction: null });
        }
    },
    /**
     * One toast after starting several services, once all have settled: the failures stay
     * visible (with Logs) instead of being replaced by the next service's "is running".
     */
    _reportBulkStart: async (starts, { readyMessage } = {}) => {
        const results = await Promise.allSettled(starts.map(s => s.promise));
        const failed = starts.filter((s, i) => results[i].status !== 'fulfilled' || results[i].value !== true).map(s => s.name);
        const { t, showToast } = get();
        if (failed.length) {
            showToast(t('bulkStartFailed', { ok: starts.length - failed.length, failed: failed.join(', ') }), 'danger', {
                action: { label: t('logs'), page: 'logs' }, key: 'bulk',
            });
        } else if (readyMessage) {
            showToast(readyMessage, 'ok', { key: 'bulk' });
        } else if (starts.length) {
            showToast(t('bulkStartOk', { count: starts.length }), 'ok', { key: 'bulk' });
        }
        return failed;
    },

    stopAll: async () => {
        if (get().bulkAction) return;
        set({ bulkAction: 'stop' });
        get().showToast(get().t('stoppingAllServices'), 'warn');
        try {
            await Promise.allSettled(get().services
                .filter(svc => svc.type !== 'php' && svc.status === 'running')
                .map(svc => get().toggleService(svc.id, 'stop')));
        } finally {
            set({ bulkAction: null });
        }
    },

    /** App-level error/warning: shown in the Apache log tab and kept in logs/devstack-app.log. */
    recordAppIssue: (text, level = 'err', { fileOnly = false } = {}) => {
        if (!fileOnly) get().addServiceLog('apache', text, level);
        const d = new Date();
        const stamp = `${d.toLocaleDateString('sv-SE')} ${d.toLocaleTimeString('sv-SE')}`;
        import('@tauri-apps/api/core')
            .then(({ invoke }) => invoke('append_app_log', { line: `${stamp} [${level}] ${text}` }))
            .catch(() => {});
    },

    addServiceLog: (type, m, l = 'info') => get().addServiceLogs(type, [{ m, l }]),

    /** Appends several lines in one store update (a streamed log can deliver dozens at once). */
    addServiceLogs: (type, lines) => set(s => {
        const t = new Date().toLocaleTimeString();
        return { logs: { ...s.logs, [type]: [...(s.logs[type] || []), ...lines.map(({ m, l = 'info' }) => ({ t, m, l }))].slice(-200) } };
    }),

    checkServicesRunning: async () => {
        try {
            const { invoke } = await import('@tauri-apps/api/core');
            const devDir = get().settings.devStackDir || 'C:/devstack';
            const procList = await invoke('scan_processes', { devDir });

            // Prepare list of ports to check in ONE batch call to Rust
            const portsToCheck = get().services.map(s => parseInt(s.port) || 0);
            const conflicts = await invoke('check_ports_status', { ports: portsToCheck });

            const nextState = (s) => {
                const webMatches = procList.filter(p => p.type === 'web');
                const webProc = webMatches.find(p => p.is_devstack);
                const isApacheRunning = !!webProc;
                const runningApacheVersion = getVersionFromServicePath(webProc?.path, 'apache');
                const apacheVersions = (() => {
                    if (!runningApacheVersion) return s.apacheVersions;
                    const hasVersion = s.apacheVersions.some(v => v.version === runningApacheVersion);
                    const next = s.apacheVersions.map(v => ({
                        ...v,
                        installed: v.version === runningApacheVersion ? true : v.installed,
                        active: v.version === runningApacheVersion
                    }));

                    if (hasVersion) return next;
                    return [
                        ...next,
                        { version: runningApacheVersion, installed: true, active: true, installing: false },
                    ].sort((a, b) => b.version.localeCompare(a.version, undefined, { numeric: true }));
                })();

                return {
                    apacheVersions,
                    services: s.services.map((svc, i) => {
                        if (svc.type === 'php') {
                            // PHP runs inside Apache (mod_php) or as the FastCGI pools of the sites.
                            const hasFcgiSite = get()._sitesWithFcgi().some(site => site.fcgi);
                            const hasActivePhp = s.phpVersions.some(v => v.active && v.installed);
                            const fcgiUp = !hasFcgiSite || Object.entries(s.procs || {}).some(([id, p]) => id.startsWith('fcgi:') && p.running);
                            const phpRunning = isApacheRunning && hasActivePhp && fcgiUp;
                            return {
                                ...svc,
                                status: phpRunning ? 'running' : 'stopped',
                                pid: phpRunning ? 'Apache' : null,
                                memory: '—',
                                path: hasFcgiSite ? get().t('phpRunsFcgi') : get().t('phpRunsModule'),
                                portConflict: conflicts[i]
                            };
                        }

                        const matches = procList.filter(p => p.type === svc.type);
                        const proc = matches.find(p => p.is_devstack);

                        if (proc) {
                            if (svc.status === 'stopping') return svc; // Keep spinner while it dies

                            return {
                                ...svc,
                                status: 'running',
                                pid: proc.pid,
                                version: svc.type === 'mail' ? (s.settings.mailpitVersion || proc.version || svc.version) : (proc.version || svc.version),
                                memory: proc.memory + ' MB',
                                path: proc.path,
                                portConflict: false,
                                // The process is up; whether it accepts connections yet is separate.
                                listening: !!conflicts[i],
                            };
                        }

                        if (svc.status === 'starting') return svc;

                        // Use the result from the batch port check
                        // Don't show conflict if service is actively starting/stopping
                        const isTransitioning = svc.status === 'starting' || svc.status === 'stopping';
                        return { ...svc, status: 'stopped', pid: null, memory: '—', path: '', portConflict: isTransitioning ? false : conflicts[i] };
                    })
                };
            };
            // Most polls change nothing: skip the update, which would re-render every subscriber
            // and re-persist the store. `memory` is not shown anywhere and changes every poll.
            const current = get();
            const next = nextState(current);
            if (!sameRows(next.services, current.services, ['memory']) || !sameRows(next.apacheVersions, current.apacheVersions)) {
                set(next);
            }
            await get()._refreshPortOwners();
        } catch (e) {
            console.error('checkServicesRunning failed:', e);
        }
    },

    _isDevstackExe: (exe) => {
        const devDir = (get().settings.devStackDir || '').replace(/\//g, '\\').toLowerCase();
        return !!devDir && (exe || '').toLowerCase().startsWith(devDir);
    },

    /** Name, PID, exe and Windows service of the program holding a stopped service's port. */
    _refreshPortOwners: async () => {
        const { invoke } = await import('@tauri-apps/api/core');
        // Look an owner up once when a conflict appears (or the port changes), not on every
        // poll. Services the user runs externally need none.
        const lookups = get().services
            .filter(svc => svc.portConflict && svc.status !== 'running' && parseInt(svc.port) && !svc.useExternal)
            .filter(svc => svc.portOwner?.port !== parseInt(svc.port))
            .map(async svc => {
                const owner = await invoke('port_owner', { port: parseInt(svc.port) }).catch(() => null);
                return [svc.id, owner && { ...owner, port: parseInt(svc.port) }];
            });
        const owners = Object.fromEntries(await Promise.all(lookups));
        const current = get().services;
        const services = current.map(svc => {
            if (!svc.portConflict || svc.status === 'running' || svc.useExternal) return svc.portOwner ? { ...svc, portOwner: null } : svc;
            return svc.id in owners ? { ...svc, portOwner: owners[svc.id] || null } : svc;
        });
        // Nothing looked up or cleared: no update (it would re-render every subscriber).
        if (services.some((svc, i) => svc !== current[i])) set({ services });
    },

    /** The non-DevStack process listening on one of the service's ports, if any. */
    _externalPortOwner: async (svc) => {
        const { invoke } = await import('@tauri-apps/api/core');
        const ports = [parseInt(svc.port)];
        if (svc.type === 'mail') ports.push(parseInt(get().settings.mailUiPort || 8025));
        if (svc.type === 'storage') ports.push(parseInt(svc.port) + 1);
        for (const port of ports.filter(Boolean)) {
            const owner = await invoke('port_owner', { port }).catch(() => null);
            if (owner && !get()._isDevstackExe(owner.exe)) return { ...owner, port };
        }
        return null;
    },

    stopWindowsService: async (svc) => {
        const name = svc.portOwner?.service;
        if (!name) return;
        const { invoke } = await import('@tauri-apps/api/core');
        try {
            await invoke('stop_windows_service', { name });
            get().showToast(get().t('windowsServiceStopped', { name }), 'ok');
        } catch (e) {
            get().showToast(`${e}`, 'danger');
        }
        await new Promise(r => setTimeout(r, 1000));
        await get().checkServicesRunning();
    },

    useExternalService: (id) => set(s => ({
        services: s.services.map(svc => svc.id === id ? { ...svc, useExternal: true } : svc),
    })),

    killPort: async (port) => {
        try {
            const { invoke } = await import('@tauri-apps/api/core');
            const success = await invoke('kill_process_by_port', { port: parseInt(port) });
            if (success) {
                set(s => ({
                    portConflicts: { ...s.portConflicts, [port]: null },
                    services: s.services.map(svc =>
                        parseInt(svc.port) === parseInt(port)
                            ? { ...svc, portConflict: false }
                            : svc
                    )
                }));
                get().showToast(get().t('portKilled', { port }), 'ok');
                await new Promise(r => setTimeout(r, 350));
                await get().checkServicesRunning();
                await new Promise(r => setTimeout(r, 350));
                await get().checkServicesRunning();
                const svc = get().services.find(s => parseInt(s.port) === parseInt(port));
                if (svc?.portConflict) {
                    get().showToast(get().t('portStillBusy', { port }), 'warn');
                }
            } else {
                get().showToast(get().t('portKillRequestingAdmin', { port }), 'info');
                const elevated = await invoke('kill_process_by_port_admin', { port: parseInt(port) });
                await new Promise(r => setTimeout(r, 500));
                await get().checkServicesRunning();
                await new Promise(r => setTimeout(r, 400));
                await get().checkServicesRunning();

                const svc = get().services.find(s => parseInt(s.port) === parseInt(port));
                if (elevated && !svc?.portConflict) {
                    set(s => ({
                        portConflicts: { ...s.portConflicts, [port]: null },
                        services: s.services.map(item =>
                            parseInt(item.port) === parseInt(port)
                                ? { ...item, portConflict: false }
                                : item
                        )
                    }));
                    get().showToast(get().t('portKilledAdmin', { port }), 'ok');
                } else {
                    get().showToast(get().t('portKillFailedAdmin', { port }), 'danger');
                }
            }
        } catch {
            get().showToast(get().t('portKillFailed'), 'danger');
        }
    },

    /**
     * Runs `fn` as the only action on service `id`: double clicks, Start All during
     * auto-start and Restart while starting used to launch a second httpd/mysqld. A thrown
     * error is reported, and the row never stays spinning. Returns false when busy.
     */
    _withService: async (id, fn) => {
        if (busyServices.has(id)) {
            const name = get().services.find(s => s.id === id)?.name || '';
            get().showToast(get().t('serviceBusy', { name }), 'info', { key: `svc:${id}` });
            return false;
        }
        busyServices.add(id);
        try {
            return await fn();
        } catch (e) {
            const name = get().services.find(s => s.id === id)?.name || '';
            get().showToast(get().t('serviceActionFailed', { name, error: `${e}` }), 'danger', { key: `svc:${id}` });
            console.error('service action failed:', e);
            return false;
        } finally {
            busyServices.delete(id);
            set(s => ({
                services: s.services.map(sv => sv.id === id && (sv.status === 'starting' || sv.status === 'stopping')
                    ? { ...sv, status: sv.pid ? 'running' : 'stopped' }
                    : sv),
            }));
        }
    },

    toggleService: async (id, action) => {
        if (action === 'restart' && get().services.find(s => s.id === id)?.type === 'web') return get().restartApache();
        return get()._withService(id, () => get()._toggleService(id, action));
    },

    /** `opts` reach the start function (Apache: `{ configVerified }`). */
    _toggleService: async (id, action, opts = {}) => {
        const t0 = performance.now();
        const svc = get().services.find(s => s.id === id);
        if (!svc) return;

        if (svc.type === 'php') {
            get().showToast(get().t('phpFollowsApache'), 'info');
            return;
        }

        if (action === 'restart') {
            const isRunning = svc.status === 'running' || svc.pid;
            get().showToast(get().t('restarting', { name: svc.name }), 'info', { key: `svc:${id}` });
            if (isRunning) {
                if (!(await get()._toggleService(id, 'stop'))) return false;
                await new Promise(r => setTimeout(r, 500));
            }
            return get()._toggleService(id, 'start');
        }

        let activeVer = svc.version;
        if (svc.type === 'web') activeVer = get().apacheVersions.find(v => v.active && v.installed)?.version || activeVer || '...';
        if (svc.type === 'db') activeVer = get().mysqlVersions.find(v => v.active && v.installed)?.version || activeVer || '...';
        if (svc.type === 'php') activeVer = get().phpVersions.find(v => v.active && v.installed)?.version || activeVer || '...';
        if (svc.type === 'mail') activeVer = get().settings.mailpitVersion || activeVer;
        // Unknown versions ('Latest', '-', '...') are left out instead of showing "vLatest".
        const ver = `${activeVer || ''}`.replace(/^v/i, '');
        const verLabel = /^\d/.test(ver) ? ` v${ver}` : '';
        const svcLabel = `${svc.name.replace(' (DevStack)', '')}${verLabel} (Port: ${svc.port})`;

        const isRunning = svc.status === 'running' || svc.pid;
        const shouldStop = action ? action === 'stop' : isRunning;
        const logType = svc.type === 'web' ? 'apache' : svc.type === 'db' ? 'mysql' : svc.type === 'cache' ? 'redis' : svc.type === 'mail' ? 'mail' : svc.type === 'storage' ? 'storage' : 'php';

        console.log(`[Timer] Toggle clicked for ${svc.name} - Action: ${shouldStop ? 'STOP' : 'START'}`);

        if (shouldStop) {
            get().showToast(get().t('serviceStopping', { name: svcLabel }), 'info', { key: `svc:${id}` });
            get().addServiceLog(logType, get().t('serviceStopping', { name: svcLabel }), 'warn');
            set(s => ({ services: s.services.map(sv => sv.id === id ? { ...sv, status: 'stopping' } : sv) }));

            const name = svc.type === 'web' ? 'httpd.exe' : svc.type === 'db' ? 'mysqld.exe' : svc.type === 'cache' ? 'redis-server.exe' : svc.type === 'mail' ? 'mailpit.exe' : svc.type === 'storage' ? 'minio.exe' : 'php-cgi.exe';
            const { invoke } = await import('@tauri-apps/api/core');

            const t1 = performance.now();
            if (svc.type === 'storage') await invoke('proc_stop', { id: 'minio' });
            const killed = await invoke('kill_process_by_name_exact', { name });
            if (svc.type === 'php') await invoke('kill_process_by_name_exact', { name: 'php.exe' });
            console.log(`[Timer] Native Rust kill done in ${(performance.now() - t1).toFixed(2)}ms`);

            if (!killed && parseInt(svc.port) > 0) {
                // Started by an elevated DevStack: a normal kill is denied, so ask UAC right away.
                const owner = await invoke('port_owner', { port: parseInt(svc.port) }).catch(() => null);
                if (owner?.name?.toLowerCase() === name) {
                    get().addServiceLog(logType, get().t('stopNeedsAdmin'), 'warn');
                    await invoke('kill_process_by_port_admin', { port: parseInt(svc.port) });
                }
            }
            const success = await get()._pollUntilStable(id, 'stopped');
            console.log(`[Timer] Total Stop Time: ${(performance.now() - t0).toFixed(2)}ms`);

            if (success) {
                // Only now: if httpd survived (UAC declined), its sites must keep their PHP.
                if (svc.type === 'web') await get().stopFcgiPools();
                get().showToast(get().t('serviceStoppedToast', { name: svcLabel }), 'ok', { key: `svc:${id}` });
                get().addServiceLog(logType, get().t('serviceStoppedToast', { name: svcLabel }), 'ok');
            } else {
                get().showToast(get().t('stopFailed', { name: svcLabel }), 'danger', { key: `svc:${id}` });
                get().addServiceLog(logType, get().t('stopFailed', { name: svcLabel }), 'err');
            }
            return success;
        } else {
            const owner = await get()._externalPortOwner(svc);
            if (owner) {
                const message = get().t('portOwnedBy', {
                    port: owner.port,
                    name: owner.service ? get().t('windowsServiceLabel', { name: owner.service }) : owner.name,
                    pid: owner.pid,
                    exe: owner.exe || '?',
                });
                get().showToast(message, 'danger', { key: `svc:${id}` });
                get().addServiceLog(logType, message, 'err');
                set(s => ({ services: s.services.map(sv => sv.id === id ? { ...sv, portConflict: true, portOwner: owner } : sv) }));
                return false;
            }
            get().showToast(get().t('serviceStarting', { name: svcLabel }), 'info', { key: `svc:${id}` });
            get().addServiceLog(logType, get().t('serviceStarting', { name: svcLabel }), 'info');
            set(s => ({ services: s.services.map(sv => sv.id === id ? { ...sv, status: 'starting' } : sv) }));

            let started = true;
            const t1 = performance.now();

            if (svc.type === 'web') started = await get().startApache(opts);
            if (svc.type === 'db') started = await get().startMysql();
            if (svc.type === 'php') started = await get().startPhp();
            if (svc.type === 'cache') started = await get().startRedis();
            if (svc.type === 'mail') started = await get().startMailpit();
            if (svc.type === 'storage') started = await get().startMinio();

            console.log(`[Timer] Native Rust spawn done in ${(performance.now() - t1).toFixed(2)}ms`);

            if (started === false) {
                get().addServiceLog(logType, get().t('serviceStartFailedLog', { name: svcLabel }), 'err');
                set(s => ({ services: s.services.map(sv => sv.id === id ? { ...sv, status: 'stopped' } : sv) }));
                return false;
            }

            // MySQL can need much longer before it listens (crash recovery, slow disk, antivirus).
            const success = await get()._pollUntilStable(id, 'running', svc.type === 'db' ? 22 : 12);
            console.log(`[Timer] Total Start Time: ${(performance.now() - t0).toFixed(2)}ms`);

            if (success) {
                const finalPid = get().services.find(s => s.id === id)?.pid || 'Unknown';
                get().showToast(get().t('serviceRunningToast', { name: svcLabel }), 'ok', { key: `svc:${id}` });
                get().addServiceLog(logType, get().t('serviceStartedLog', { name: svcLabel, pid: finalPid }), 'ok');
            } else {
                // No process left: it exited on startup (bad config, missing DLL, port taken).
                const alive = !!get().services.find(s => s.id === id)?.pid;
                const message = alive
                    ? get().t('serviceNotAnswering', { name: svcLabel, port: svc.port })
                    : get().t('serviceExited', { name: svcLabel });
                get().showToast(message, 'danger', { action: { label: get().t('logs'), page: 'logs', log: logType }, key: `svc:${id}` });
                get().addServiceLog(logType, message, 'err');
            }
            return success;
        }
    },

    _pollUntilStable: async (id, targetStatus, maxAttempts = 12) => {
        // Delays aligned with Rust scan_processes 500ms throttle
        // Each delay >= 500ms ensures fresh process data on every poll
        const delays = [300, 500, 600, 800, 1000, 1000, 1500, 1500, 2000, 2000, 2000, 2000];

        let seen = false;
        for (let i = 0; i < maxAttempts; i++) {
            // Give the OS a tiny fraction of time to spin up the process tree
            const delay = delays[i] || 2000;
            await new Promise(r => setTimeout(r, delay));

            await get().checkServicesRunning();
            const svc = get().services.find(s => s.id === id);
            if (!svc) continue;
            if (targetStatus !== 'running') {
                if (svc.status === targetStatus) return true;
                continue;
            }
            // A live process is not enough: Apache, MySQL and Redis must also answer on their
            // port (always 127.0.0.1). Mailpit may listen on a LAN address the check cannot reach.
            const portChecked = ['web', 'db', 'cache'].includes(svc.type) && parseInt(svc.port) > 0;
            if (svc.status === 'running' && (svc.listening || !portChecked)) return true;
            seen ||= !!svc.pid;
            // Gone again, or never appeared: it crashed on startup, so stop waiting.
            if ((seen && !svc.pid) || (!seen && i >= 3)) break;
        }

        // Fallback if timed out: reset to stopped if it was starting, or running if it failed to stop
        set(s => ({
            services: s.services.map(sv => {
                if (sv.id === id) {
                    if (sv.status === 'starting') return { ...sv, status: 'stopped' };
                    if (sv.status === 'stopping') return { ...sv, status: 'running' };
                }
                return sv;
            })
        }));
        return false;
    },

    updateServicePort: async (id, port) => {
        const { t, showToast } = get();
        const intPort = Number(String(port).trim());
        const { invoke } = await import('@tauri-apps/api/core');
        const oldPort = parseInt(get().services.find(s => s.id === id)?.port) || 0;
        if (!Number.isInteger(intPort) || intPort < 1 || intPort > 65535) {
            showToast(t('portInvalid', { port }), 'warn');
            return false;
        }
        if (intPort === oldPort) return true; // clicked into the field and out again: nothing to write
        const clash = get().services.find(s => s.id !== id && parseInt(s.port) === intPort);
        if (clash) {
            showToast(t('portUsedByService', { port: intPort, name: clash.name }), 'warn');
            return false;
        }

        set(s => ({
            services: s.services.map(sv => sv.id === id ? { ...sv, port: intPort } : sv)
        }));

        const svc = get().services.find(s => s.id === id);
        if (svc?.type === 'web') get().updateSettings({ port80: intPort });
        if (svc?.type === 'web' && intPort !== oldPort) {
            // Vhosts (*:port) and httpd.conf `Listen` both follow the new port.
            if (get()._managedSites().length) await get().applySites({ restart: false });
            if (svc.status === 'running') await get().restartApache();
        }
        if (svc?.type === 'db') {
            get().updateSettings({ portMySQL: intPort });
            // Sync with my.ini
            const activeV = get().mysqlVersions.find(v => v.active)?.version;
            if (activeV) {
                const iniPath = getMysqlDir(get(), activeV).replace(/\//g, '\\') + '\\my.ini';
                await invoke('update_ini_value', { filePath: iniPath, key: 'port', value: intPort.toString() });
            }
        }
        if (svc?.type === 'cache') get().updateSettings({ portRedis: intPort });
        if (svc?.type === 'php') get().updateSettings({ portPHP: intPort });
        if (svc?.type === 'mail') get().updateSettings({ mailSmtpPort: intPort });

        // Apache restarts above; the others keep listening on the old port until restarted.
        if (svc?.status === 'running' && svc.type !== 'web') {
            showToast(t('portSavedRestart', { name: svc.name, port: intPort }), 'warn');
        } else {
            showToast(t('portSaved', { name: svc?.name, port: intPort }), 'ok');
        }
        get().checkServicesRunning();
        return true;
    },

    /** Writes the AI agent guide (AGENTS.md + CLAUDE.md) to the DevStack folder. */
    _writeAgentGuide: async () => {
        try {
            const { invoke } = await import('@tauri-apps/api/core');
            const [{ agentGuideWrites }, { default: template }] = await Promise.all([
                import('../lib/agentGuide'),
                import('../lib/agent-guide.md?raw'),
            ]);
            const st = get();
            const devDir = getDevDir(st);
            const read = (name) => invoke('read_text_file', { path: `${devDir}/${name}` }).catch(() => null);
            const [agents, claude] = await Promise.all([read('AGENTS.md'), read('CLAUDE.md')]);
            const writes = agentGuideWrites(template, { devDir, wwwDir: getWwwDir(st) }, { agents, claude });
            for (const [name, content] of writes) {
                await invoke('write_text_file', { path: `${devDir}/${name}`, content });
            }
        } catch (e) {
            console.error('agent guide write failed:', e);
        }
    },

    initApp: async () => {
        try {
            const { invoke } = await import('@tauri-apps/api/core');
            const settings = get().settings;
            const normalizedDevDir = (settings.devStackDir || '').replace(/\\/g, '/').replace(/\/+$/, '');
            const normalizedRootPath = (settings.rootPath || '').replace(/\\/g, '/').replace(/\/+$/, '');
            const normalizedInstallBase = (settings.installBaseDir || '').replace(/\\/g, '/').replace(/\/+$/, '');
            const isDefaultPath =
                normalizedDevDir.toLowerCase() === 'c:/devstack' &&
                normalizedRootPath.toLowerCase() === 'c:/devstack/www';
            const isMissingPath = !settings.devStackDir || !settings.rootPath;
            const detectedBaseDir = await invoke('detect_install_base_dir');
            if (detectedBaseDir) {
                const baseDir = detectedBaseDir.replace(/\\/g, '/').replace(/\/+$/, '');
                const rootPath = `${baseDir}/www`;
                const installDirChanged =
                    !!normalizedInstallBase &&
                    normalizedInstallBase.toLowerCase() !== baseDir.toLowerCase();
                const legacyPersistedDirMismatch =
                    !normalizedInstallBase &&
                    !!normalizedDevDir &&
                    normalizedDevDir.toLowerCase() !== baseDir.toLowerCase();
                const shouldAdoptInstallDir =
                    installDirChanged ||
                    legacyPersistedDirMismatch ||
                    ((!settings.installPathInitialized && (isDefaultPath || isMissingPath)) || isDefaultPath);

                const wasFreshInstall = await invoke('ensure_install_marker', { baseDir });

                if (shouldAdoptInstallDir) {
                    await invoke('ensure_devstack_layout', { baseDir });

                    if (wasFreshInstall || installDirChanged || legacyPersistedDirMismatch) {
                        get()._resetPersistedForFreshInstall(baseDir);
                    } else {
                        set(s => ({
                            settings: {
                                ...s.settings,
                                devStackDir: baseDir,
                                rootPath,
                                installPathInitialized: true,
                                installBaseDir: baseDir,
                            }
                        }));
                    }

                } else if (!normalizedInstallBase) {
                    set(s => ({
                        settings: {
                            ...s.settings,
                            installBaseDir: baseDir,
                        }
                    }));
                }
            }
        } catch (e) {
            console.error('install path initialization failed:', e);
        }
        // Process kills (stop, close, quit) only touch binaries inside this folder.
        await import('@tauri-apps/api/core')
            .then(({ invoke }) => invoke('set_devstack_dir', { dir: get().settings.devStackDir || '' }))
            .catch(e => console.error('set_devstack_dir failed:', e));
        get()._writeAgentGuide();
        get().syncAgentApi();

        // Sync persisted ports to services
        const s = get().settings;
        set(state => ({
            services: state.services.map(svc => {
                if (svc.type === 'web') return { ...svc, port: s.port80 || svc.port };
                if (svc.type === 'db') return { ...svc, port: s.portMySQL || svc.port };
                if (svc.type === 'cache') return { ...svc, port: s.portRedis || svc.port };
                if (svc.type === 'php') return { ...svc, port: s.portPHP || svc.port };
                if (svc.type === 'mail') return { ...svc, port: s.mailSmtpPort || svc.port, version: s.mailpitVersion || svc.version };
                return svc;
            })
        }));

        // Independent scans run together; each updates its own part of the store, and one
        // failing scan must not stop the rest of startup.
        await Promise.allSettled([
            get().detectElevation?.(),
            get().syncStartOnBootSetting?.(),
            get().scanInstalledApache(),
            get().scanInstalledPhp(),
            get().scanInstalledMysql(),
            get().scanInstalledNode?.(),
            get().resolveRedis(),
            get().scanSites(),
            get().initProcesses(),
        ]);
        // Needs the versions, sites and processes found above.
        await get().checkServicesRunning();
        await get()._adoptFcgiPoolsAfterRestart();
        await get().ensurePhpCaConfig();
        get().loadHostsFile();

        const { invoke } = await import('@tauri-apps/api/core');
        const mailpitInstalled = await invoke('path_exists', { path: getMailpitExe(get()) }).catch(() => false);
        // Mailpit auto-starts by default once it is installed (.env files expect SMTP on :1025).
        if (mailpitInstalled && get().settings.autoStartMap?.[5] === undefined) {
            get().updateSettings({ autoStartMap: { ...(get().settings.autoStartMap || {}), 5: true } });
        }
        const autoMap = get().settings.autoStartMap || {};
        const autoStarts = get().services
            .filter(svc => svc.type !== 'php' && autoMap[svc.id] === true && svc.status !== 'running')
            .filter(svc => !svc.portConflict) // Prevent infinite spinning
            .filter(svc => svc.type !== 'mail' || mailpitInstalled) // nothing to start; no toast at launch
            .map(svc => ({ name: svc.name, promise: get().toggleService(svc.id) }));

        // "Ready" only once the auto-started services are up (or a summary of what failed).
        // Checking while they are still "starting" would flag them as not running.
        get()._reportBulkStart(autoStarts, { readyMessage: get().t('devstackReady') }).then(() => get().runGuideChecks());
        get().fetchServiceLogs('apache');
    },

    openTerminal: async (prjPath, shell = 'cmd') => {
        const s = get().settings;
        const devDir = (s.devStackDir || 'C:/devstack');
        const targetPath = (prjPath || s.rootPath || devDir).replace(/\//g, '\\');
        const site = prjPath && get().sites.find(x => x.path.replace(/\\/g, '/') === prjPath.replace(/\\/g, '/'));
        const cfg = site ? get().siteConfigs[site.key] : null;
        const { invoke } = await import('@tauri-apps/api/core');
        try {
            await invoke('open_devstack_terminal', {
                shell,
                cwd: targetPath,
                pathPrefix: get().devstackPathPrefix(cfg?.phpVersion, cfg?.nodeVersion),
                env: site ? get().siteEnv(site) : get().devstackCaEnv(),
            });
        } catch (e) {
            get().showToast(`${e}`, 'danger');
        }
    },

    checkPortConflict: async (port) => {
        if (!port || port === '—') return false;
        try {
            const intPort = parseInt(port);
            const { invoke } = await import('@tauri-apps/api/core');
            const [isBusy] = await invoke('check_ports_status', { ports: [intPort] });

            if (isBusy) {
                set(s => ({ portConflicts: { ...s.portConflicts, [port]: { inUse: true, pid: 'Unknown' } } }));
                return true;
            }
            set(s => ({ portConflicts: { ...s.portConflicts, [port]: null } }));
            return false;
        } catch (e) {
            console.error('checkPortConflict failed:', e);
            return false;
        }
    },

    _activeListeners: {},
    fetchServiceLogs: async (type) => {
        try {
            const { invoke } = await import('@tauri-apps/api/core');
            const { settings, apacheVersions, mysqlVersions } = get();
            let logPath = "";

            if (type === 'apache') {
                const act = apacheVersions.find(a => a.active && a.installed);
                if (act) {
                    const base = getApacheDir(get(), act.version);
                    // Match the file in your screenshot: "error_log" (underscore)
                    logPath = `${base}/logs/error_log`;
                    // Backup check if underscore version doesn't exist
                    const altPath = `${base}/logs/error.log`;
                    const exists = await invoke('path_exists', { path: logPath.replace(/\//g, '\\') });
                    if (!exists) {
                        const altExists = await invoke('path_exists', { path: altPath.replace(/\//g, '\\') });
                        if (altExists) logPath = altPath;
                    }
                }
            } else if (type === 'mysql') {
                const act = mysqlVersions.find(m => m.active && m.installed);
                if (act) {
                    const base = getMysqlDir(get(), act.version);
                    // Check standard locations
                    const paths = [
                        `${base}/data/mysql_error.log`,
                        `${base}/mysql_error.log`,
                        `${base}/data/${settings.computerName || 'mysql'}.err`
                    ];
                    for (const p of paths) {
                        if (await invoke('path_exists', { path: p.replace(/\//g, '\\') })) {
                            logPath = p;
                            break;
                        }
                    }
                }
            }

            if (logPath) {
                const normalizedPath = logPath.replace(/\//g, '\\');
                const exists = await invoke('path_exists', { path: normalizedPath });

                if (!exists) {
                    get().addServiceLog(type, get().t('logFileNotFoundAt', { path: normalizedPath }), 'warn');
                    return;
                }

                const tail = await invoke('read_file_tail', { path: normalizedPath, lines: 50 });
                if (tail) {
                    const lines = tail.split('\n').filter(l => l.trim()).map(m => ({
                        t: 'File',
                        m,
                        l: m.toLowerCase().includes('error') ? 'err' : 'info'
                    }));
                    set(s => ({ logs: { ...s.logs, [type]: [...(s.logs[type] || []), ...lines].slice(-200) } }));
                }
            }
        } catch (e) {
            console.error('fetchServiceLogs failed', e);
            get().addServiceLog(type, get().t('logLoadFailed', { error: e.message || `${e}` }), 'err');
        }
    },

    streamServiceLogs: async (type) => {
        const { _activeListeners, addServiceLog } = get();
        if (_activeListeners[type]) return;
        // Claim the slot before any await: the Logs page and switchLog both call this.
        const claim = () => {};
        set(s => ({ _activeListeners: { ...s._activeListeners, [type]: claim } }));
        let streaming = false;

        try {
            const { invoke } = await import('@tauri-apps/api/core');
            const { listen } = await import('@tauri-apps/api/event');
            const { settings, apacheVersions, mysqlVersions } = get();

            let logPath = "";
            if (type === 'apache') {
                const act = apacheVersions.find(a => a.active && a.installed);
                if (act) {
                    const base = getApacheDir(get(), act.version);
                    logPath = `${base}/logs/error_log`;
                    const altPath = `${base}/logs/error.log`;
                    const exists = await invoke('path_exists', { path: logPath.replace(/\//g, '\\') });
                    if (!exists) {
                        const altExists = await invoke('path_exists', { path: altPath.replace(/\//g, '\\') });
                        if (altExists) logPath = altPath;
                    }
                }
            } else if (type === 'mysql') {
                const act = mysqlVersions.find(m => m.active && m.installed);
                if (act) {
                    const base = getMysqlDir(get(), act.version);
                    const paths = [
                        `${base}/data/mysql_error.log`,
                        `${base}/mysql_error.log`,
                        `${base}/data/error.log`
                    ];
                    for (const p of paths) {
                        if (await invoke('path_exists', { path: p.replace(/\//g, '\\') })) {
                            logPath = p;
                            break;
                        }
                    }
                }
            }

            if (logPath) {
                const normalizedPath = logPath.replace(/\//g, '\\');
                const exists = await invoke('path_exists', { path: normalizedPath });

                if (!exists) {
                    addServiceLog(type, get().t('logFileNotCreated'), 'warn');
                    return;
                }

                const eventName = `log-stream-${type}`;
                // One event per line arrives in bursts: buffer and update the store every 150 ms.
                let pending = [];
                let flushTimer = null;
                const unlisten = await listen(eventName, (event) => {
                    pending.push({ m: `[File] ${event.payload}`, l: event.payload.toLowerCase().includes('error') ? 'err' : 'info' });
                    flushTimer ||= setTimeout(() => {
                        flushTimer = null;
                        const lines = pending;
                        pending = [];
                        get().addServiceLogs(type, lines);
                    }, 150);
                });

                // The generation lets a late stop end only this stream, never a newer one.
                const generation = await invoke('stream_log_file', {
                    eventName,
                    path: normalizedPath
                });
                const stop = () => {
                    unlisten();
                    invoke('stop_log_stream', { eventName, generation }).catch(() => {});
                };

                if (get()._activeListeners[type] !== claim) {
                    // Streaming was stopped while this was starting.
                    stop();
                    return;
                }
                set(s => ({ _activeListeners: { ...s._activeListeners, [type]: stop } }));
                streaming = true;
            }
        } catch (e) {
            console.error(`Stream ${type} failed`, e);
            addServiceLog(type, get().t('logStreamFailed', { error: e.message || `${e}` }), 'err');
        } finally {
            // No stream started (no log file yet, no active version, error): free the slot
            // so the next tab switch tries again.
            if (!streaming && get()._activeListeners[type] === claim) {
                set(s => {
                    const { [type]: _claim, ...rest } = s._activeListeners;
                    return { _activeListeners: rest };
                });
            }
        }
    },

    stopStreamingLogs: () => {
        const { _activeListeners } = get();
        Object.values(_activeListeners).forEach(un => un());
        set({ _activeListeners: {} });
    }
});
