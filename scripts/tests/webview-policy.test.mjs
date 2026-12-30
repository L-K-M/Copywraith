import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const config = JSON.parse(readFileSync(new URL('../../src-tauri/tauri.conf.json', import.meta.url), 'utf8'));
const csp = config.app.security.csp;
const directives = Object.fromEntries(
	csp.split(';').map((part) => {
		const [name, ...sources] = part.trim().split(/\s+/);
		return [name, sources.join(' ')];
	})
);

test('the popup policy allows the licences dialog iframe', () => {
	const dialog = readFileSync(new URL('../../src/lib/components/LicensesDialog.svelte', import.meta.url), 'utf8');
	assert.match(dialog, /<iframe[^>]+src=/);
	assert.match(directives['frame-src'] ?? '', /(^|\s)'self'(\s|$)/);
	assert.match(directives['frame-ancestors'] ?? '', /(^|\s)'self'(\s|$)/);
	assert.doesNotMatch(directives['frame-ancestors'] ?? '', /(^|\s)'none'(\s|$)/);
});

test('the popup policy allows local assets and Tauri IPC', () => {
	assert.match(directives['default-src'] ?? '', /(^|\s)'self'(\s|$)/);
	assert.match(directives['script-src'] ?? '', /(^|\s)'self'(\s|$)/);
	const connect = directives['connect-src'] ?? '';
	assert.match(connect, /(^|\s)ipc:(\s|$)/);
	assert.match(connect, /(^|\s)http:\/\/ipc\.localhost(\s|$)/);
	assert.doesNotMatch(csp, /unsafe-eval/);
});
