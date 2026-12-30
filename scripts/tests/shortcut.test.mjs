import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/shortcut.ts', import.meta.url), 'utf8');
const shortcut = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
	compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(shortcut, shortcut.exports);
const { SHORTCUT_ACTIONS, acceleratorFromEvent, formatAccelerator, localShortcutProblem, modifiersHeld, parseAccelerator, shortcutProblemSentence } = shortcut.exports;

const mac = 'macos';
const linux = 'linux';
const key = (code, overrides = {}) => ({ code, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...overrides });
const earlier = (...pairs) => pairs.map(([action, accelerator]) => ({ action, accelerator }));

test('shortcuts are shown with symbols on a Mac and names elsewhere', () => {
	// Apple's order: Control, Option, Shift, Command.
	assert.equal(formatAccelerator('CmdOrCtrl+Shift+V', mac), '⇧⌘V');
	assert.equal(formatAccelerator('CmdOrCtrl+Shift+Alt+V', mac), '⌥⇧⌘V');
	assert.equal(formatAccelerator('Ctrl+Alt+Shift+Super+F5', mac), '⌃⌥⇧⌘F5');
	assert.equal(formatAccelerator('CommandOrControl+Shift+V', linux), 'Ctrl+Shift+V');
	assert.equal(formatAccelerator('Super+Alt+ArrowUp', linux), 'Alt+Super+↑');
	assert.equal(formatAccelerator('Ctrl+Alt+Super+Shift+T', 'windows'), 'Ctrl+Alt+Shift+Super+T');
	assert.equal(formatAccelerator('Super+Comma', mac), '⌘,');
	assert.equal(formatAccelerator('super+comma', mac), '⌘,');
	assert.equal(formatAccelerator('Ctrl+pageup', linux), 'Ctrl+PageUp');
});

test('what is not an accelerator is shown as it is stored', () => {
	assert.equal(formatAccelerator('', mac), '');
	assert.equal(formatAccelerator('  ', linux), '');
	assert.equal(formatAccelerator('paste things', mac), 'paste things');
	assert.equal(formatAccelerator(' Meta+V ', linux), 'Meta+V');
});

test('a key event becomes an accelerator for the platform that sent it', () => {
	assert.equal(acceleratorFromEvent(key('KeyV', { metaKey: true, shiftKey: true }), mac), 'CmdOrCtrl+Shift+V');
	assert.equal(acceleratorFromEvent(key('KeyV', { ctrlKey: true, shiftKey: true }), linux), 'CmdOrCtrl+Shift+V');
	assert.equal(acceleratorFromEvent(key('KeyV', { ctrlKey: true }), mac), 'Ctrl+V');
	assert.equal(acceleratorFromEvent(key('KeyV', { metaKey: true }), linux), 'Super+V');
	assert.equal(acceleratorFromEvent(key('KeyE', { ctrlKey: true, altKey: true }), 'windows'), 'CmdOrCtrl+Alt+E');
	assert.equal(acceleratorFromEvent(key('Digit1', { metaKey: true }), mac), 'CmdOrCtrl+1');
	assert.equal(acceleratorFromEvent(key('F12', { ctrlKey: true }), linux), 'CmdOrCtrl+F12');
	assert.equal(acceleratorFromEvent(key('Comma', { metaKey: true }), mac), 'CmdOrCtrl+Comma');
	assert.equal(acceleratorFromEvent(key('NumpadEnter', { metaKey: true }), mac), 'CmdOrCtrl+Enter');
	assert.equal(acceleratorFromEvent(key('Space'), linux), 'Space');
	assert.equal(acceleratorFromEvent(key('ArrowDown', { ctrlKey: true }), mac), 'Ctrl+ArrowDown');
});

test('modifier keys alone and keys Copywraith cannot use give no accelerator', () => {
	for (const code of ['ShiftLeft', 'ControlLeft', 'AltLeft', 'MetaLeft', 'OSLeft', 'CapsLock', 'Fn', 'Escape', 'ContextMenu', 'AudioVolumeUp', 'Numpad1', 'IntlRo']) {
		assert.equal(acceleratorFromEvent(key(code, { metaKey: true, ctrlKey: true }), mac), null, code);
	}
});

test('the modifiers held so far are shown while the main key is waited for', () => {
	assert.equal(modifiersHeld(key('ShiftLeft', { metaKey: true, shiftKey: true }), mac), '⇧⌘');
	assert.equal(modifiersHeld(key('ControlLeft', { ctrlKey: true, altKey: true }), linux), 'Ctrl+Alt+');
	assert.equal(modifiersHeld(key('AltLeft'), mac), '');
});

test('the flags are read from a real event, which keeps them behind getters', () => {
	class Held {
		get code() { return 'ShiftLeft'; }
		get metaKey() { return true; }
		get ctrlKey() { return false; }
		get altKey() { return false; }
		get shiftKey() { return true; }
	}
	// Spreading such an object loses every flag: { ...new Held() } has no own properties.
	assert.equal(Object.keys({ ...new Held() }).length, 0);
	assert.equal(modifiersHeld(new Held(), mac), '⇧⌘');
	assert.equal(acceleratorFromEvent(new Held(), mac), null, 'a modifier key alone is no shortcut');
});

test('an accelerator is read the way the desktop app reads it', () => {
	assert.deepEqual(parseAccelerator(' CmdOrCtrl + Shift + V ', mac), { control: false, alt: false, shift: true, super: true, key: 'V' });
	assert.deepEqual(parseAccelerator('Ctrl+Shift+V', mac), { control: true, alt: false, shift: true, super: false, key: 'V' });
	assert.deepEqual(parseAccelerator('CommandOrControl+Shift+V', linux), { control: true, alt: false, shift: true, super: false, key: 'V' });
	assert.equal(parseAccelerator('Ctrl+,', mac).key, ',');
	assert.equal(parseAccelerator('ctrl+shift+v', mac).key, 'V');
	for (const unreadable of ['', 'V+', 'Ctrl++V', 'Ctrl+Shift', 'paste', 'Ctrl+V+Shift', 'Ctrl+V+B', 'Ctrl+Meta+V', 'Ctrl+Spacebar']) {
		assert.equal(parseAccelerator(unreadable, mac), null, unreadable);
	}
});

test('a key without Command, Control, Option or Super is a problem before it is saved', () => {
	assert.deepEqual(localShortcutProblem('V', mac, []), { kind: 'bare_key' });
	assert.deepEqual(localShortcutProblem('Shift+V', mac, []), { kind: 'bare_key' });
	assert.deepEqual(localShortcutProblem('F5', linux, []), { kind: 'bare_key' });
	assert.equal(localShortcutProblem('Ctrl+F5', linux, []), null);
	assert.equal(localShortcutProblem('Alt+V', mac, []), null);
	assert.equal(localShortcutProblem('Super+V', linux, []), null);
	// The desktop app names what it cannot read.
	assert.equal(localShortcutProblem('Meta+V', linux, []), null);
	assert.equal(localShortcutProblem('', mac, []), null);
});

test('the keys of an earlier action cannot be used again, however they are spelled', () => {
	const starred = earlier(['toggle_popup', 'CmdOrCtrl+Shift+V']);
	assert.deepEqual(localShortcutProblem('CommandOrControl+shift+v', linux, starred), { kind: 'duplicate_of', action: 'toggle_popup' });
	assert.deepEqual(localShortcutProblem('Super+Shift+V', mac, starred), { kind: 'duplicate_of', action: 'toggle_popup' });
	// Ctrl and Cmd are different keys on a Mac.
	assert.equal(localShortcutProblem('Ctrl+Shift+V', mac, starred), null);
	assert.deepEqual(localShortcutProblem('Ctrl+Shift+V', linux, starred), { kind: 'duplicate_of', action: 'toggle_popup' });
});

test('the third shortcut is compared with the first as well as the second', () => {
	const toggle = 'Ctrl+Alt+T';
	const plaintext = localShortcutProblem('ctrl+alt+t', linux, earlier(['toggle_popup', toggle], ['starred_popup', 'Super+B']));
	assert.deepEqual(plaintext, { kind: 'duplicate_of', action: 'toggle_popup' });
	assert.equal(localShortcutProblem('Ctrl+Alt+U', linux, earlier(['toggle_popup', toggle])), null);
	// A shortcut is never a repeat of itself, and an earlier unreadable one is not compared.
	assert.equal(localShortcutProblem('Super+K', linux, earlier(['toggle_popup', 'nonsense'])), null);
});

test('each problem has a sentence that says what to do', () => {
	assert.equal(
		shortcutProblemSentence({ kind: 'invalid' }, mac),
		'Copywraith cannot read this shortcut. Click it and press the keys you want.'
	);
	assert.equal(shortcutProblemSentence({ kind: 'bare_key' }, mac), 'A key without ⌘, ⌃ or ⌥ would stop that key in every app.');
	assert.equal(shortcutProblemSentence({ kind: 'bare_key' }, linux), 'A key without Ctrl, Alt or Super would stop that key in every app.');
	assert.equal(shortcutProblemSentence({ kind: 'duplicate_of', action: 'toggle_popup' }, mac), 'Same keys as Toggle Popup.');
	assert.equal(
		shortcutProblemSentence({ kind: 'refused' }, linux),
		'The system did not take these keys. Another app probably uses them.'
	);
	assert.deepEqual(SHORTCUT_ACTIONS.map((action) => action.id), ['toggle_popup', 'starred_popup', 'paste_plaintext']);
});
