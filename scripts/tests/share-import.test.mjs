import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/shareImport.ts', import.meta.url), 'utf8');
const module = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(module, module.exports);

const { summarizeShareImport, describeRejectedShares, rejectedShareReason } = module.exports;

test('imported items alone report a complete import and a toast', () => {
  assert.deepEqual(summarizeShareImport({ imported: 2, skipped: 0 }), {
    title: 'Share Import Complete',
    message: 'Imported 2 shared items.',
    detail: 'Shared items are now in local history.',
    notify: 'Imported 2 shared items.',
    keepOpen: false
  });
  assert.equal(summarizeShareImport({ imported: 1, skipped: 0 }).notify, 'Imported 1 shared item.');
  assert.equal(summarizeShareImport({ imported: 1, skipped: 0 }).keepOpen, false);
});

test('a skipped file next to imported items is named and keeps the import toast', () => {
  const summary = summarizeShareImport({
    imported: 1,
    skipped: 0,
    rejected: [{ file_name: 'holiday.mp4', reason: 'too_large' }]
  });
  assert.equal(summary.title, 'Share Import Finished with Warnings');
  assert.equal(summary.message, 'Imported 1 shared item.');
  assert.equal(summary.detail, 'holiday.mp4 is larger than 64 MB and was not imported.');
  assert.equal(summary.notify, 'Imported 1 shared item.');
  assert.equal(summary.keepOpen, true);
});

test('a share with only skipped files says why and does not claim nothing was waiting', () => {
  const summary = summarizeShareImport({
    imported: 0,
    skipped: 0,
    rejected: [{ file_name: 'clip.mov', reason: 'unreadable' }]
  });
  assert.equal(summary.title, 'Shared Items Skipped');
  assert.equal(summary.message, 'One shared file was not imported.');
  assert.equal(summary.detail, 'clip.mov could not be read and was not imported.');
  assert.equal(summary.notify, null);
  assert.equal(summary.keepOpen, true);
});

test('several skipped files are counted', () => {
  const summary = summarizeShareImport({
    imported: 0,
    skipped: 0,
    rejected: [
      { file_name: 'a.bin', reason: 'too_large' },
      { file_name: 'b.bin', reason: 'unknown' }
    ]
  });
  assert.equal(summary.message, '2 shared files were not imported.');
  assert.equal(summary.detail, 'a.bin is larger than 64 MB and was not imported. b.bin could not be imported.');
  assert.equal(summary.keepOpen, true);
});

test('a duplicate share says it is already in history', () => {
  const summary = summarizeShareImport({ imported: 0, skipped: 1 });
  assert.equal(summary.title, 'Nothing New to Import');
  assert.match(summary.message, /already in your history/);
  assert.equal(summary.notify, null);
  assert.equal(summary.keepOpen, false);
});

test('an empty share keeps the neutral waiting message', () => {
  const summary = summarizeShareImport({ imported: 0, skipped: 0 });
  assert.equal(summary.title, 'No Shared Items Imported');
  assert.equal(summary.message, 'No new shared items were waiting.');
  assert.equal(summary.keepOpen, false);
});

test('missing names and unknown reasons stay neutral', () => {
  assert.equal(describeRejectedShares([{ file_name: '  ', reason: 'weird' }]), 'A shared file could not be imported.');
  assert.equal(rejectedShareReason('too_large'), 'is larger than 64 MB and was not imported.');
});
