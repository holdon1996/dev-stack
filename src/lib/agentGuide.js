// Guide for AI coding agents, written to the DevStack folder: AGENTS.md (Codex, Cursor, …)
// and CLAUDE.md, which imports it (Claude Code also reads it from projects under www).
import { toWinPath } from './paths.js';

export const GUIDE_MARK = '<!-- devstack:agent-guide';
export const CLAUDE_IMPORT = '@AGENTS.md\n';

/**
 * `[fileName, content]` pairs to write. `current` holds the files' contents, null when
 * missing. DevStack refreshes its own AGENTS.md; a file the user wrote is left alone.
 */
export function agentGuideWrites(template, { devDir, wwwDir }, current) {
    const guide = template
        .replaceAll('{{DEVSTACK_DIR}}', toWinPath(devDir))
        .replaceAll('{{WWW_DIR}}', toWinPath(wwwDir));
    const writes = [];
    if (current.agents === null || (current.agents !== guide && current.agents.startsWith(GUIDE_MARK))) {
        writes.push(['AGENTS.md', guide]);
    }
    if (current.claude === null) writes.push(['CLAUDE.md', CLAUDE_IMPORT]);
    return writes;
}
