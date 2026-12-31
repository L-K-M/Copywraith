import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/shortcut.ts', import.meta.url), 'utf8');
const shortcut = { exports: {} };
new Function('module', 'exports', ts.transpileModule(source, {
	compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
}).outputText)(shortcut, shortcut.exports);
const { SHORTCUT_ACTIONS, formatAccelerator, localShortcutProblem, modifiersHeld, onKeyLettersChanged, parseAccelerator, recordKey, rememberKeyLetter, shortcutProblemSentence, unusableKeySentence } = shortcut.exports;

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

const typed = (code, key, overrides = {}) => ({ code, key, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...overrides });
const QWERTZ_Z = { code: 'KeyY', key: 'z', ctrlKey: true, shiftKey: true };
const QWERTZ_SHIFT_Z = { code: 'KeyY', key: 'Z', ctrlKey: true, shiftKey: true };

function memoryStorage() {
    const data = new Map();
    return { getItem: (name) => data.get(name) ?? null, setItem: (name, value) => data.set(name, value), dump: () => Object.fromEntries(data) };
}

test('the key that was pressed becomes an accelerator for the platform that sent it', () => {
    // A Mac takes the key by where it sits, so its name is the US one.
    assert.deepEqual(recordKey(typed('KeyV', 'v', { metaKey: true, shiftKey: true }), mac), { state: 'shortcut', accelerator: 'CmdOrCtrl+Shift+V' });
    assert.deepEqual(recordKey(typed('KeyV', '√', { metaKey: true, shiftKey: true, altKey: true }), mac), { state: 'shortcut', accelerator: 'CmdOrCtrl+Alt+Shift+V' });
    assert.deepEqual(recordKey(typed('KeyV', 'v', { ctrlKey: true }), mac), { state: 'shortcut', accelerator: 'Ctrl+V' });
    assert.deepEqual(recordKey(typed('Digit1', '1', { metaKey: true }), mac), { state: 'shortcut', accelerator: 'CmdOrCtrl+1' });

    // Elsewhere the letter and the character count, not the position.
    assert.deepEqual(recordKey(typed('KeyV', 'v', { ctrlKey: true, shiftKey: true }), linux), { state: 'shortcut', accelerator: 'CmdOrCtrl+Shift+V' });
    assert.deepEqual(recordKey(typed('KeyV', 'v', { metaKey: true }), linux), { state: 'shortcut', accelerator: 'Super+V' });
    assert.deepEqual(recordKey(typed('KeyK', 'k', { altKey: true }), 'windows'), { state: 'shortcut', accelerator: 'Alt+K' });
    // Digits keep their position: on an AZERTY keyboard the same key types & without Shift.
    assert.deepEqual(recordKey(typed('Digit1', '1', { ctrlKey: true, shiftKey: true }), linux), { state: 'shortcut', accelerator: 'CmdOrCtrl+Shift+1' });
    assert.deepEqual(recordKey(typed('Digit1', '&', { ctrlKey: true }), linux), { state: 'shortcut', accelerator: 'CmdOrCtrl+1' });
    assert.deepEqual(recordKey(typed('F12', 'F12', { ctrlKey: true }), linux), { state: 'shortcut', accelerator: 'CmdOrCtrl+F12' });
    assert.deepEqual(recordKey(typed('Enter', 'Enter', { metaKey: true }), mac), { state: 'shortcut', accelerator: 'CmdOrCtrl+Enter' });
    assert.deepEqual(recordKey(typed('Space', ' '), linux), { state: 'shortcut', accelerator: 'Space' });
    assert.deepEqual(recordKey(typed('ArrowDown', 'ArrowDown', { ctrlKey: true }), mac), { state: 'shortcut', accelerator: 'Ctrl+ArrowDown' });
    assert.deepEqual(recordKey(typed('F13', 'F13'), linux), { state: 'shortcut', accelerator: 'F13' });
});

test('on a Swiss, German or Austrian keyboard the key printed Z is the shortcut Z outside a Mac', () => {
    // It sits where Y sits on a US keyboard and sends the code KeyY.
    for (const platform of ['linux', 'windows']) {
        for (const press of [QWERTZ_Z, QWERTZ_SHIFT_Z]) {
            assert.deepEqual(recordKey(typed(press.code, press.key, press), platform), { state: 'shortcut', accelerator: 'CmdOrCtrl+Shift+Z' }, platform);
        }
    }
    // Windows and Linux register the key that types the letter, so the one printed Z answers.
    assert.equal(formatAccelerator('CmdOrCtrl+Shift+Z', linux), 'Ctrl+Shift+Z');
});

test('a Mac stores the position of the key and shows what it typed', () => {
    const storage = memoryStorage();
    // Before anything was recorded the key has its US name.
    assert.equal(formatAccelerator('CmdOrCtrl+Y', mac), '⌘Y');
    assert.deepEqual(recordKey(typed('KeyY', 'z', { metaKey: true }), mac), { state: 'shortcut', accelerator: 'CmdOrCtrl+Y' });

    rememberKeyLetter(typed('KeyY', 'z', { metaKey: true }), mac, storage);
    assert.equal(formatAccelerator('CmdOrCtrl+Y', mac), '⌘Z');
    // The key printed Y sits where Z sits on a US keyboard; until it was recorded it keeps that name.
    assert.equal(formatAccelerator('CmdOrCtrl+Shift+Z', mac), '⇧⌘Z');
    rememberKeyLetter(typed('KeyZ', 'Y', { metaKey: true, shiftKey: true }), mac, storage);
    assert.equal(formatAccelerator('CmdOrCtrl+Shift+Z', mac), '⇧⌘Y');
    // It is remembered for the next time Settings is opened.
    assert.deepEqual(Object.keys(storage.dump()), ['copywraith.key-letters']);
    assert.deepEqual(JSON.parse(storage.dump()['copywraith.key-letters']), { KeyY: 'Z', KeyZ: 'Y' });

    // On other systems the stored name is what counts, and nothing is kept.
    rememberKeyLetter(typed('KeyY', 'y', { ctrlKey: true }), linux, storage);
    assert.equal(formatAccelerator('CmdOrCtrl+Y', linux), 'Ctrl+Y');
    // With Option down a key types something else; that is not what it is called.
    assert.equal(formatAccelerator('CmdOrCtrl+Alt+V', mac), '⌥⌘V');

    // The keyboard was changed to a US one and the key typed Y: Z is forgotten.
    rememberKeyLetter(typed('KeyY', 'y', { metaKey: true }), mac, storage);
    assert.equal(formatAccelerator('CmdOrCtrl+Y', mac), '⌘Y');
    assert.deepEqual(JSON.parse(storage.dump()['copywraith.key-letters']), { KeyZ: 'Y' });
    rememberKeyLetter(typed('KeyZ', 'z', { metaKey: true, shiftKey: true }), mac, storage);
    assert.equal(formatAccelerator('CmdOrCtrl+Shift+Z', mac), '⇧⌘Z');
    assert.deepEqual(storage.dump()['copywraith.key-letters'], '{}');
});

test('with Shift down a Mac learns a letter only, and a digit keeps its digit', () => {
    const storage = memoryStorage();
    // On a US keyboard Shift+Command+1 types ! and Shift+Command+; types :; neither is the key's name.
    rememberKeyLetter(typed('Digit1', '!', { metaKey: true, shiftKey: true }), mac, storage);
    rememberKeyLetter(typed('Semicolon', ':', { metaKey: true, shiftKey: true }), mac, storage);
    assert.equal(formatAccelerator('CmdOrCtrl+1', mac), '⌘1');
    assert.equal(formatAccelerator('CmdOrCtrl+Shift+Semicolon', mac), '⇧⌘;');
    // A Swiss keyboard's Z is reached with Shift too, and it is a letter.
    rememberKeyLetter(typed('KeyY', 'Z', { metaKey: true, shiftKey: true }), mac, storage);
    assert.equal(formatAccelerator('CmdOrCtrl+Shift+Y', mac), '⇧⌘Z');
    // A digit is never learned, on any layout.
    rememberKeyLetter(typed('Digit1', '&', { metaKey: true }), mac, storage);
    assert.deepEqual(JSON.parse(storage.dump()['copywraith.key-letters']), { KeyY: 'Z' });

    // What is shown follows a change: a row that shows the same key is told.
    let told = 0;
    const stop = onKeyLettersChanged(() => (told += 1));
    rememberKeyLetter(typed('KeyZ', 'Y', { metaKey: true }), mac, storage);
    assert.equal(told, 1);
    rememberKeyLetter(typed('Digit1', '!', { metaKey: true, shiftKey: true }), mac, storage);
    rememberKeyLetter(typed('KeyQ', 'q', { ctrlKey: true }), linux, storage);
    assert.equal(told, 1, 'nothing new was learned, so nobody is told');
    stop();
    rememberKeyLetter(typed('KeyX', 'X', { metaKey: true }), mac, storage);
    assert.equal(told, 1, 'a listener that stopped is not told');
});

test('the number pad is recorded under its own names', () => {
    // Its Enter is another key for the system than the one above Shift.
    for (const platform of [mac, linux, 'windows']) {
        const command = platform === mac ? { metaKey: true } : { ctrlKey: true };
        assert.deepEqual(recordKey(typed('NumpadEnter', 'Enter', command), platform), { state: 'shortcut', accelerator: 'CmdOrCtrl+NumpadEnter' }, platform);
        assert.deepEqual(recordKey(typed('NumpadAdd', '+', command), platform), { state: 'shortcut', accelerator: 'CmdOrCtrl+NumpadAdd' }, platform);
        assert.deepEqual(recordKey(typed('Numpad5', '5', { altKey: true }), platform), { state: 'shortcut', accelerator: 'Alt+Numpad5' }, platform);
        // They type, so they need a modifier.
        assert.deepEqual(recordKey(typed('NumpadEnter', 'Enter'), platform), { state: 'shortcut', accelerator: 'NumpadEnter' }, platform);
        assert.deepEqual(localShortcutProblem('NumpadEnter', platform, []), { kind: 'bare_key' }, platform);
        assert.equal(localShortcutProblem('Ctrl+NumpadEnter', platform, []), null, platform);
    }
    assert.equal(formatAccelerator('CmdOrCtrl+NumpadEnter', mac), '⌘Num Enter');
    assert.equal(formatAccelerator('Ctrl+NumpadAdd', linux), 'Ctrl+Num +');
    assert.equal(formatAccelerator('Alt+Numpad5', linux), 'Alt+Num 5');
});

test('a key that types something else on this keyboard is refused with a sentence', () => {
    // The ü key on a German keyboard sits where a US semicolon is.
    const umlaut = recordKey(typed('Semicolon', 'ü', { ctrlKey: true }), linux);
    assert.deepEqual(umlaut, { state: 'unusable', reason: 'keyboard' });
    assert.match(unusableKeySentence(umlaut.reason), /keyboard/i);

    // With Alt or AltGr down, a letter key can type a character or start a dead key: nothing is guessed.
    assert.deepEqual(recordKey(typed('KeyE', '€', { ctrlKey: true, altKey: true }), 'windows'), { state: 'unusable', reason: 'keyboard' });
    assert.deepEqual(recordKey(typed('KeyQ', '@', { ctrlKey: true, altKey: true }), linux), { state: 'unusable', reason: 'keyboard' });
    assert.deepEqual(recordKey(typed('KeyE', 'Dead', { altKey: true }), linux), { state: 'unusable', reason: 'keyboard' });
    // A Cyrillic letter: Windows names the key by its position, Linux cannot use it.
    assert.deepEqual(recordKey(typed('KeyV', 'м', { ctrlKey: true }), 'windows'), { state: 'shortcut', accelerator: 'CmdOrCtrl+V' });
    assert.deepEqual(recordKey(typed('KeyV', 'м', { ctrlKey: true }), linux), { state: 'unusable', reason: 'keyboard' });

    // The same key is fine when it typed what it types on a US keyboard.
    assert.deepEqual(recordKey(typed('Semicolon', ':', { ctrlKey: true, shiftKey: true }), linux), { state: 'shortcut', accelerator: 'CmdOrCtrl+Shift+Semicolon' });
    assert.deepEqual(recordKey(typed('Semicolon', ';', { ctrlKey: true }), linux), { state: 'shortcut', accelerator: 'CmdOrCtrl+Semicolon' });
    // A Mac takes the position, so the key is usable there whatever it typed.
    assert.deepEqual(recordKey(typed('Semicolon', 'ü', { ctrlKey: true }), mac), { state: 'shortcut', accelerator: 'Ctrl+Semicolon' });
});

test('modifier keys alone and keys Copywraith cannot use are named', () => {
    for (const code of ['ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight', 'AltLeft', 'AltRight', 'MetaLeft', 'MetaRight', 'OSLeft', 'OSRight', 'Fn']) {
        assert.deepEqual(recordKey(typed(code, 'Shift', { metaKey: true, ctrlKey: true }), mac), { state: 'waiting', pressed: '⌃⌘' }, code);
    }
    for (const code of ['Escape', 'CapsLock', 'ContextMenu', 'AudioVolumeUp', 'IntlRo']) {
        const result = recordKey(typed(code, 'AudioVolumeUp', { metaKey: true }), mac);
        assert.deepEqual(result, { state: 'unusable', reason: 'unsupported' }, code);
    }
    assert.match(unusableKeySentence('unsupported'), /cannot use that key/);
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
	assert.deepEqual(recordKey(new Held(), mac), { state: 'waiting', pressed: '⇧⌘' }, 'a modifier key alone is no shortcut');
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
	assert.deepEqual(localShortcutProblem('Enter', linux, []), { kind: 'bare_key' });
	assert.equal(localShortcutProblem('F5', linux, []), null, 'a function key may be a shortcut on its own');
	assert.equal(localShortcutProblem('Ctrl+F5', linux, []), null);
	assert.equal(localShortcutProblem('Alt+V', mac, []), null);
	assert.equal(localShortcutProblem('Super+V', linux, []), null);
	// The desktop app names what it cannot read.
	assert.equal(localShortcutProblem('Meta+V', linux, []), null);
	assert.equal(localShortcutProblem('', mac, []), null);
});

// The desktop app's Rust test reads the same list, so both agree on every key in it.
const examples = JSON.parse(readFileSync(new URL('../../src-tauri/src/shortcut_examples.json', import.meta.url), 'utf8'));

test('function keys and keys that neither type nor edit may be a shortcut on their own', () => {
	for (const platform of [mac, linux]) {
		for (const accelerator of examples.alone) assert.equal(localShortcutProblem(accelerator, platform, []), null, accelerator);
		for (const accelerator of examples.needs_a_modifier) assert.deepEqual(localShortcutProblem(accelerator, platform, []), { kind: 'bare_key' }, accelerator);
		for (const accelerator of examples.with_a_modifier) assert.equal(localShortcutProblem(accelerator, platform, []), null, accelerator);
	}
	// A macro keyboard sends F13 to F24 for exactly this.
	assert.deepEqual(recordKey(typed('F24', 'F24'), linux), { state: 'shortcut', accelerator: 'F24' });
	assert.equal(formatAccelerator('Shift+F9', mac), '⇧F9');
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
	assert.equal(shortcutProblemSentence({ kind: 'bare_key' }, mac), 'A letter or symbol without ⌘, ⌃ or ⌥ would stop that key in every app.');
	assert.equal(shortcutProblemSentence({ kind: 'bare_key' }, linux), 'A letter or symbol without Ctrl, Alt or Super would stop that key in every app.');
	assert.equal(shortcutProblemSentence({ kind: 'duplicate_of', action: 'toggle_popup' }, mac), 'Same keys as Toggle Popup.');
	assert.equal(
		shortcutProblemSentence({ kind: 'refused' }, linux),
		'The system did not take these keys. Another app probably uses them.'
	);
	assert.deepEqual(SHORTCUT_ACTIONS.map((action) => action.id), ['toggle_popup', 'starred_popup', 'paste_plaintext']);
});
