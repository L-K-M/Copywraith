import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/listState.ts', import.meta.url), 'utf8');
const module = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
	compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(module, module.exports);
const { emptyListState } = module.exports;

const empty = { loading: false, error: false, count: 0, filter: '', starredOnly: false };

test('a list with rows has no empty state, even while refreshing or after a failed reload', () => {
	assert.equal(emptyListState({ ...empty, count: 3 }), null);
	assert.equal(emptyListState({ ...empty, count: 3, loading: true }), null);
	assert.equal(emptyListState({ ...empty, count: 3, error: true }), null);
});

test('initial loading wins over an empty history', () => {
	assert.equal(emptyListState({ ...empty, loading: true }), 'loading');
});

test('a failed load is its own state', () => {
	assert.equal(emptyListState({ ...empty, error: true }), 'error');
	assert.equal(emptyListState({ ...empty, error: true, filter: 'x' }), 'error');
});

test('empty history, no matches, no stars and no starred matches are distinct', () => {
	assert.equal(emptyListState(empty), 'empty');
	assert.equal(emptyListState({ ...empty, filter: 'zzzz' }), 'no-matches');
	assert.equal(emptyListState({ ...empty, starredOnly: true }), 'no-starred');
	assert.equal(emptyListState({ ...empty, starredOnly: true, filter: 'zzzz' }), 'no-starred-matches');
});
