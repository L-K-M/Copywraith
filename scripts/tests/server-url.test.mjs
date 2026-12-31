import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

function load() {
	const source = readFileSync(new URL('../../src/lib/util/serverUrl.ts', import.meta.url), 'utf8');
	const module = { exports: {} };
	new Function('module', 'exports', ts.transpileModule(source, {
		compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
	}).outputText)(module, module.exports);
	return module.exports.validateServerUrl;
}

const validateServerUrl = load();

for (const url of ['', 'http://192.168.1.5:3742', 'https://copywraith.example/path']) {
	test(`${JSON.stringify(url)} is accepted`, () => {
		assert.equal(validateServerUrl(url), null);
	});
}

for (const url of [
	'http://alice:secret@192.168.1.5:3742',
	'https://token@copywraith.example',
	'ftp://192.168.1.5',
	'not a url'
]) {
	test(`${JSON.stringify(url)} is rejected without echoing a password`, () => {
		const message = validateServerUrl(url);
		assert.ok(message);
		assert.doesNotMatch(message, /secret|token/);
	});
}
