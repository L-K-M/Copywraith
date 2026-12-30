import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/androidBack.ts', import.meta.url), 'utf8');
const module = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(module, module.exports);

const { resolveBackAction } = module.exports;

test('back closes the preview before anything below it', () => {
  assert.equal(
    resolveBackAction({ previewOpen: true, settingsOpen: true, syncDetailsOpen: true }),
    'close-preview'
  );
});

test('back closes settings when no preview is open', () => {
  assert.equal(
    resolveBackAction({ previewOpen: false, settingsOpen: true, syncDetailsOpen: true }),
    'close-settings'
  );
});

test('back closes sync details when it is the only dialog', () => {
  assert.equal(
    resolveBackAction({ previewOpen: false, settingsOpen: false, syncDetailsOpen: true }),
    'close-sync-details'
  );
});

test('back has nothing to close when no dialog is open', () => {
  assert.equal(
    resolveBackAction({ previewOpen: false, settingsOpen: false, syncDetailsOpen: false }),
    'none'
  );
});

test('back closes the result of a share import first', () => {
  assert.equal(
    resolveBackAction({
      shareResultOpen: true,
      previewOpen: true,
      settingsOpen: true,
      syncDetailsOpen: false
    }),
    'close-share-result'
  );
});
