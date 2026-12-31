import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/readBlobInChunks.ts', import.meta.url), 'utf8');
const module = { exports: {} };
new Function(
	'module',
	'exports',
	ts.transpileModule(source, {
		compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
	}).outputText
)(module, module.exports);
const { readBlobInChunks } = module.exports;

test('multi-byte characters split across small slices stay intact', async () => {
	const original = 'Grüezi, 好世界 😀🚀 end\uFEFFmore ü 好 😀';
	for (const chunkSize of [1, 2, 3, 4, 5, 7, 11]) {
		const pieces = [];
		await readBlobInChunks(new Blob([original]), chunkSize, async (piece) => {
			pieces.push(piece);
		});
		assert.equal(pieces.join(''), original, `chunk size ${chunkSize}`);
	}
});

test('seconds pause is supported and order is preserved', async () => {
	const original = 'ü好😀'.repeat(500);
	const pieces = [];
	await readBlobInChunks(new Blob([original]), 7, async (piece) => {
		await Promise.resolve();
		pieces.push(piece);
	});
	assert.equal(pieces.join(''), original);
});

test('invalid UTF-8 gives a clear error', async () => {
	const bad = new Blob([new Uint8Array([0x66, 0x6f, 0x80, 0xff])]);
	await assert.rejects(
		() => readBlobInChunks(bad, 2, () => {}),
		/The selected file is not valid UTF-8 text\./
	);
});
