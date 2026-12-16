import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { agentGuideWrites, CLAUDE_IMPORT, GUIDE_MARK } from './agentGuide.js';

const template = readFileSync(new URL('./agent-guide.md', import.meta.url), 'utf8');
const dirs = { devDir: 'D:/devstack', wwwDir: 'D:/devstack/www' };

test('fresh folder gets both files with real paths', () => {
    const writes = agentGuideWrites(template, dirs, { agents: null, claude: null });
    assert.deepEqual(writes.map(w => w[0]), ['AGENTS.md', 'CLAUDE.md']);
    const guide = writes[0][1];
    assert.ok(guide.startsWith(GUIDE_MARK));
    assert.ok(guide.includes('D:\\devstack\\www\\shop-api'));
    assert.ok(!guide.includes('{{'));
    assert.equal(writes[1][1], CLAUDE_IMPORT);
});

test('own guide is refreshed, user files are kept', () => {
    const current = agentGuideWrites(template, dirs, { agents: null, claude: null })[0][1];
    assert.deepEqual(agentGuideWrites(template, dirs, { agents: current, claude: 'mine' }), []);
    assert.deepEqual(agentGuideWrites(template, dirs, { agents: `${GUIDE_MARK} old -->`, claude: 'mine' }).map(w => w[0]), ['AGENTS.md']);
    assert.deepEqual(agentGuideWrites(template, dirs, { agents: '# my notes', claude: 'mine' }), []);
});
