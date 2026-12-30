import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/listState.ts', import.meta.url), 'utf8');
const module = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
	compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(module, module.exports);
const { emptyListState, listCountLabel } = module.exports;

const empty = { loading: false, error: false, count: 0, filter: '', starredOnly: false };

test('a list with rows has no empty state, even while refreshing or after a failed reload', () => {
	assert.equal(emptyListState({ ...empty, count: 3 }), null);
	assert.equal(emptyListState({ ...empty, count: 3, loading: true }), null);
	assert.equal(emptyListState({ ...empty, count: 3, error: true }), null);
});

test('initial loading is its own state', () => {
	const state = emptyListState({ ...empty, loading: true });
	assert.equal(state.kind, 'loading');
	assert.equal(state.body, null);
	assert.deepEqual(state.actions, []);
});

test('a failed load has a title, no redundant body and one retry action', () => {
	for (const extra of [{}, { filter: 'x' }, { starredOnly: true }]) {
		const state = emptyListState({ ...empty, error: true, ...extra });
		assert.equal(state.kind, 'error');
		assert.equal(state.title, 'Clipboard history could not be loaded.');
		assert.equal(state.body, null);
		assert.deepEqual(state.actions, [{ label: 'Retry', action: 'retry' }]);
	}
});

test('empty history copy depends on desktop, phone and paused capture', () => {
	const desktop = emptyListState(empty);
	assert.equal(desktop.kind, 'empty');
	assert.equal(desktop.title, 'Nothing in your clipboard history yet.');
	assert.equal(desktop.body, 'Copy some text, a link, or an image. It will show up here.');
	assert.deepEqual(desktop.actions, []);

	const mobile = emptyListState({ ...empty, mobile: true });
	assert.match(mobile.body, /open or resume/);
	assert.match(mobile.body, /share/);
	assert.doesNotMatch(mobile.body, /Copy some text/);

	const paused = emptyListState({ ...empty, capturePaused: true });
	assert.match(paused.body, /paused/i);
	assert.doesNotMatch(paused.body, /Copy some text/);

	const pausedMobile = emptyListState({ ...empty, mobile: true, capturePaused: true });
	assert.match(pausedMobile.body, /paused/i);
});

test('empty, no matches, no stars and no starred matches carry their actions', () => {
	const noMatches = emptyListState({ ...empty, filter: 'zzzz' });
	assert.equal(noMatches.kind, 'no-matches');
	assert.equal(noMatches.title, 'No matches for "zzzz"');
	assert.equal(noMatches.body, null);
	assert.deepEqual(noMatches.actions, [{ label: 'Clear filter', action: 'clear-filter' }]);

	const noStarred = emptyListState({ ...empty, starredOnly: true });
	assert.equal(noStarred.kind, 'no-starred');
	assert.equal(noStarred.title, 'No starred clips yet.');
	assert.equal(noStarred.body, 'Star a clip to keep it here.');
	assert.deepEqual(noStarred.actions, [{ label: 'Show all clips', action: 'show-all' }]);

	const noStarredMatches = emptyListState({ ...empty, starredOnly: true, filter: 'zzzz' });
	assert.equal(noStarredMatches.kind, 'no-starred-matches');
	assert.equal(noStarredMatches.title, 'No starred clips match "zzzz"');
	assert.equal(noStarredMatches.body, null);
	assert.deepEqual(noStarredMatches.actions, [
		{ label: 'Clear filter', action: 'clear-filter' },
		{ label: 'Show all clips', action: 'show-all' }
	]);
});

test('status count labels use the plus for both items and matches', () => {
	const label = (overrides) =>
		listCountLabel({ count: 0, hasMore: false, filter: '', starredOnly: false, error: false, ...overrides });

	assert.equal(label({ error: true, count: 100, hasMore: true }), 'History unavailable');
	assert.equal(label({ count: 0 }), '0 items');
	assert.equal(label({ count: 1 }), '1 item');
	assert.equal(label({ count: 7, starredOnly: true }), '7 items (starred)');
	assert.equal(label({ count: 100 }), '100 items');
	assert.equal(label({ count: 100, hasMore: true }), '100+ items');
	assert.equal(label({ count: 1, hasMore: true }), '1+ items');

	assert.equal(label({ filter: 'ferry' }), '0 matches');
	assert.equal(label({ filter: 'ferry', count: 1 }), '1 match');
	assert.equal(label({ filter: 'ferry', count: 4 }), '4 matches');
	assert.equal(label({ filter: 'ferry', count: 100, hasMore: true }), '100+ matches');
	assert.equal(label({ filter: 'ferry', count: 1, hasMore: true }), '1+ matches');
	assert.equal(
		label({ filter: 'ferry', count: 100, hasMore: true, starredOnly: true }),
		'100+ matches (starred)'
	);
});
