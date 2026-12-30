import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/searchMatch.ts', import.meta.url), 'utf8');
const module = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
	compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(module, module.exports);
const { buildRowPreview } = module.exports;

const text = (result) => result.segments.map((segment) => segment.text).join('');
const matches = (result) => result.segments.filter((segment) => segment.match).map((segment) => segment.text);

test('no filter shows the plain preview with no marks', () => {
	const result = buildRowPreview('Meet at the boat house', 'Meet at the boat house', '');
	assert.deepEqual(result.segments, [{ text: 'Meet at the boat house', match: false }]);
	assert.equal(result.isSnippet, false);
	assert.equal(result.matchHidden, false);
});

test('a preview match is highlighted case-insensitively without changing the text', () => {
	const result = buildRowPreview('The FERRY leaves at eight', 'ignored', 'ferry');
	assert.equal(text(result), 'The FERRY leaves at eight');
	assert.deepEqual(matches(result), ['FERRY']);
	assert.equal(result.matchHidden, false);
});

test('every occurrence in the preview is marked', () => {
	const result = buildRowPreview('ferry ferry ferry', null, 'ferry');
	assert.equal(text(result), 'ferry ferry ferry');
	assert.deepEqual(matches(result), ['ferry', 'ferry', 'ferry']);
});

test('a match after the preview becomes a snippet from full text', () => {
	const full = `${'a'.repeat(250)} the ferry leaves at eight ${'b'.repeat(250)}`;
	const result = buildRowPreview(full.slice(0, 200), full, 'ferry');
	assert.equal(result.isSnippet, true);
	assert.equal(result.matchHidden, false);
	assert.ok(text(result).includes('ferry'));
	assert.ok(text(result).startsWith('…'));
	assert.ok(text(result).endsWith('…'));
	assert.deepEqual(matches(result), ['ferry']);
});

test('a snippet at the start has no leading ellipsis and collapses whitespace', () => {
	const full = `ferry\n\n   leaves\tat eight ${'z'.repeat(200)}`;
	const result = buildRowPreview('a different beginning', full, 'ferry');
	assert.ok(text(result).startsWith('ferry leaves at eight'));
	assert.ok(text(result).endsWith('…'));
});

test('a match beyond the visible text is reported as hidden without inventing a snippet', () => {
	const result = buildRowPreview('Masked preview', 'Masked preview', 'secret');
	assert.equal(result.matchHidden, true);
	assert.equal(result.isSnippet, false);
	assert.equal(text(result), 'Masked preview');
	assert.deepEqual(matches(result), []);
});

test('sensitive entries stay masked and are never highlighted', () => {
	const result = buildRowPreview('Secret value', 'Secret value', 'secret', true);
	assert.equal(result.matchHidden, false);
	assert.equal(text(result), 'Secret value');
	assert.deepEqual(matches(result), []);
});

test('right-to-left and multi-byte text is preserved', () => {
	const result = buildRowPreview('مرحبا بالعالم', 'مرحبا بالعالم', 'العالم');
	assert.equal(text(result), 'مرحبا بالعالم');
	assert.deepEqual(matches(result), ['العالم']);
	assert.equal(result.matchHidden, false);
});

test('marks stay aligned after a letter whose lower case is longer', () => {
	const preview = 'İstanbul ferry';
	const result = buildRowPreview(preview, preview, 'ferry');
	assert.equal(text(result), preview);
	assert.deepEqual(matches(result), ['ferry']);
	assert.deepEqual(result.segments, [
		{ text: 'İstanbul ', match: false },
		{ text: 'ferry', match: true }
	]);
});

test('regular-expression characters in the query match literally', () => {
	for (const query of ['.*(', '\\', '[a]', '^$', 'a|b']) {
		const preview = `literal ${query} here`;
		const result = buildRowPreview(preview, preview, query);
		assert.equal(text(result), preview, query);
		assert.deepEqual(matches(result), [query], query);
		assert.equal(result.matchHidden, false, query);
	}

	const metachar = buildRowPreview('abc', 'abc', '.');
	assert.equal(metachar.matchHidden, true);
	assert.deepEqual(matches(metachar), []);
});

test('a preview match past the visible start is trimmed to a short snippet', () => {
	const preview = `${'a'.repeat(100)} ferry ${'b'.repeat(60)}`;
	const result = buildRowPreview(preview, preview, 'ferry');
	assert.equal(result.isSnippet, true);
	assert.equal(result.matchHidden, false);
	assert.deepEqual(matches(result), ['ferry']);
	assert.ok(text(result).startsWith('…'));
	assert.ok(!text(result).startsWith('a'.repeat(30)));
	assert.ok(text(result).length < 120, text(result));
	const mark = result.segments.findIndex((segment) => segment.match);
	const before = result.segments.slice(0, mark).map((segment) => segment.text).join('');
	assert.ok(before.length <= 12, `only a little context before the match: ${JSON.stringify(before)}`);
});

test('an early preview match keeps the full preview text', () => {
	const preview = 'Meet the ferry at eight';
	const result = buildRowPreview(preview, preview, 'ferry');
	assert.equal(result.isSnippet, false);
	assert.equal(text(result), preview);
	assert.deepEqual(matches(result), ['ferry']);
});
