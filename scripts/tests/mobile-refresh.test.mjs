import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/mobileRefresh.ts', import.meta.url), 'utf8');
const module = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(module, module.exports);

const { planMobileRefresh, nextMobileRefreshFinishedAt, FOCUS_FULL_SYNC_COOLDOWN_MS } = module.exports;

const finished = 100_000;

test('an in-flight refresh skips every source', () => {
  for (const source of ['open', 'focus', 'shizuku']) {
    assert.equal(planMobileRefresh(source, { inFlight: true, lastFinishedAt: null, now: finished }), 'skip');
  }
});

test('open and Shizuku always run the full refresh', () => {
  for (const source of ['open', 'shizuku']) {
    assert.equal(planMobileRefresh(source, { inFlight: false, lastFinishedAt: finished, now: finished + 1 }), 'full');
  }
});

test('the first focus refresh runs fully', () => {
  assert.equal(planMobileRefresh('focus', { inFlight: false, lastFinishedAt: null, now: finished }), 'full');
});

test('a focus refresh just after another refresh only captures locally', () => {
  assert.equal(
    planMobileRefresh('focus', { inFlight: false, lastFinishedAt: finished, now: finished + 200 }),
    'local'
  );
  assert.equal(
    planMobileRefresh('focus', {
      inFlight: false,
      lastFinishedAt: finished,
      now: finished + FOCUS_FULL_SYNC_COOLDOWN_MS - 1
    }),
    'local'
  );
});

test('a focus refresh after the cooldown syncs again', () => {
  assert.equal(
    planMobileRefresh('focus', {
      inFlight: false,
      lastFinishedAt: finished,
      now: finished + FOCUS_FULL_SYNC_COOLDOWN_MS
    }),
    'full'
  );
});

test('a failed full sync does not start the cooldown, so a focus after 1 s syncs again', () => {
  let finished = null;
  const first = planMobileRefresh('focus', { inFlight: false, lastFinishedAt: finished, now: 1_000 });
  assert.equal(first, 'full');
  finished = nextMobileRefreshFinishedAt(finished, first, 'unreachable', 2_000);
  assert.equal(finished, null);
  assert.equal(
    planMobileRefresh('focus', { inFlight: false, lastFinishedAt: finished, now: 3_000 }),
    'full'
  );
});

test('only a full online sync sets the cooldown time', () => {
  assert.equal(nextMobileRefreshFinishedAt(null, 'full', 'online', 5_000), 5_000);
  assert.equal(nextMobileRefreshFinishedAt(5_000, 'full', 'unreachable', 6_000), 5_000);
  assert.equal(nextMobileRefreshFinishedAt(5_000, 'full', 'disabled', 6_000), 5_000);
  assert.equal(nextMobileRefreshFinishedAt(5_000, 'full', null, 6_000), 5_000);
  assert.equal(nextMobileRefreshFinishedAt(5_000, 'local', 'online', 6_000), 5_000);
});

test('full, then two local refreshes 3 s apart, makes the third focus full again', () => {
  let finished = nextMobileRefreshFinishedAt(null, 'full', 'online', 0);
  const second = planMobileRefresh('focus', { inFlight: false, lastFinishedAt: finished, now: 3_000 });
  assert.equal(second, 'local');
  finished = nextMobileRefreshFinishedAt(finished, second, null, 3_000);
  assert.equal(finished, 0);

  const third = planMobileRefresh('focus', { inFlight: false, lastFinishedAt: finished, now: 6_000 });
  assert.equal(third, 'full');
});
