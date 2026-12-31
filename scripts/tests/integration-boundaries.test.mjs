import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const source = path => readFileSync(new URL('../../' + path, import.meta.url), 'utf8');

test('the privileged clipboard observer sends clips only to the app', () => {
  const helper = source('crates/copywraith-share-target/android/src/main/java/ShizukuClipboardService.kt');
  assert.match(helper, /callback\?\.onClipboardText/);
  assert.match(helper, /isSensitiveClip\(clip\)/);
  assert.doesNotMatch(helper, /HttpURLConnection|apiKey|ServerUrl|uploadClipboardText/);
});

test('opening or resuming the phone cannot clear refused uploads or time out a progressing pull', () => {
  const page = source('src/routes/+page.svelte');
  assert.match(page, /await TauriService\.refreshSync\(\)/);
  assert.doesNotMatch(page, /TauriService\.syncNow\(|45000/);
  assert.match(source('src/lib/components/StatusBar.svelte'), /TauriService\.syncNow\(\)/);
});

test('graveyard confirmation is scoped to the displayed rows', () => {
  const dialog = source('src/lib/components/GraveyardDialog.svelte');
  assert.match(dialog, /emptyGraveyard\(entries\)/);
  assert.match(dialog, /await loadGraveyard\(\)/);
});

test('manual history cleanup uses saved server state and confirms the exact preview', () => {
  const dialog = source('src/lib/components/SettingsDialog.svelte');
  assert.match(dialog, /previewRetention\(currentRetentionLimits\(\)\)/);
  assert.match(dialog, /applyRetention\(limits, [\w.]+\)/);
});
