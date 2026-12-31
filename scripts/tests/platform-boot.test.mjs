import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

// Run the root layout load with the platform store and Tauri bridge stubbed.
// The page's first render depends on the store already holding the platform.
const source = readFileSync(new URL('../../src/routes/+layout.ts', import.meta.url), 'utf8');
const javascript = ts.transpileModule(source, {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText;

function loadLayout(getPlatform) {
  const sets = [];
  const exports = {};
  const require = (name) => {
    if (name === '#lib/tauri.ts') return { TauriService: { getPlatform } };
    if (name === '#lib/util/platform.ts') return { platform: { set: (value) => sets.push(value) } };
    throw new Error(`Unexpected import: ${name}`);
  };
  new Function('require', 'exports', javascript)(require, exports);
  return { exports, sets };
}

test('layout load resolves the platform before the page mounts', async () => {
  const { exports, sets } = loadLayout(async () => 'android');
  assert.equal(typeof exports.load, 'function');
  await exports.load();
  assert.deepEqual(sets, ['android']);
});

test('layout load falls back to an empty platform when the query fails', async () => {
  const { exports, sets } = loadLayout(async () => { throw new Error('no tauri'); });
  await exports.load();
  assert.deepEqual(sets, ['']);
});
