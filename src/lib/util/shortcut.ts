import type { ShortcutActionId, ShortcutProblem } from '#lib/types.ts';

/** The actions in the order Settings lists them. */
export const SHORTCUT_ACTIONS: ReadonlyArray<{ id: ShortcutActionId; label: string }> = [
	{ id: 'toggle_popup', label: 'Toggle Popup' },
	{ id: 'starred_popup', label: 'Starred Popup' },
	{ id: 'paste_plaintext', label: 'Paste as Plaintext' }
];

/** The modifiers of a shortcut, by the key that means them on the keyboard. */
export interface ParsedShortcut {
	control: boolean;
	alt: boolean;
	shift: boolean;
	/** Command on macOS, Super elsewhere. */
	super: boolean;
	/** The accelerator syntax's name of the main key, for example `V`, `F5` or `Comma`. */
	key: string;
}

/** Modifier tokens of the accelerator syntax and what they stand for. */
const MODIFIERS: Readonly<Record<string, 'control' | 'alt' | 'shift' | 'super' | 'cmdOrCtrl'>> = {
	option: 'alt',
	alt: 'alt',
	control: 'control',
	ctrl: 'control',
	commandorcontrol: 'cmdOrCtrl',
	commandorctrl: 'cmdOrCtrl',
	cmdorctrl: 'cmdOrCtrl',
	cmdorcontrol: 'cmdOrCtrl',
	command: 'super',
	cmd: 'super',
	super: 'super',
	shift: 'shift'
};

/** Named keys of the accelerator syntax, as the desktop app spells them. */
const NAMED_KEYS: ReadonlySet<string> = new Set([
	'Backquote',
	'Backslash',
	'BracketLeft',
	'BracketRight',
	'Comma',
	'Equal',
	'Minus',
	'Period',
	'Quote',
	'Semicolon',
	'Slash',
	'Backspace',
	'CapsLock',
	'Enter',
	'Space',
	'Tab',
	'Delete',
	'End',
	'Home',
	'Insert',
	'PageDown',
	'PageUp',
	'PrintScreen',
	'ScrollLock',
	'ArrowDown',
	'ArrowLeft',
	'ArrowRight',
	'ArrowUp',
	'Escape',
	...Array.from({ length: 26 }, (_, index) => String.fromCharCode('A'.charCodeAt(0) + index)),
	...Array.from({ length: 10 }, (_, index) => String(index)),
	...Array.from({ length: 24 }, (_, index) => `F${index + 1}`),
	...Array.from({ length: 10 }, (_, index) => `Numpad${index}`),
	'NumpadAdd',
	'NumpadDecimal',
	'NumpadDivide',
	'NumpadEnter',
	'NumpadEqual',
	'NumpadMultiply',
	'NumpadSubtract'
]);

/** What a `KeyboardEvent.code` is called in the accelerator syntax. */
const CODES: Readonly<Record<string, string>> = {
	Space: 'Space',
	Enter: 'Enter',
	Tab: 'Tab',
	Backspace: 'Backspace',
	Delete: 'Delete',
	Insert: 'Insert',
	Home: 'Home',
	End: 'End',
	PageUp: 'PageUp',
	PageDown: 'PageDown',
	ArrowUp: 'ArrowUp',
	ArrowDown: 'ArrowDown',
	ArrowLeft: 'ArrowLeft',
	ArrowRight: 'ArrowRight',
	Comma: 'Comma',
	Period: 'Period',
	Slash: 'Slash',
	Backslash: 'Backslash',
	Minus: 'Minus',
	Equal: 'Equal',
	Semicolon: 'Semicolon',
	Quote: 'Quote',
	BracketLeft: 'BracketLeft',
	BracketRight: 'BracketRight',
	Backquote: 'Backquote',
	PrintScreen: 'PrintScreen',
	...Object.fromEntries(
		Array.from({ length: 26 }, (_, index) => [
			`Key${String.fromCharCode('A'.charCodeAt(0) + index)}`,
			String.fromCharCode('A'.charCodeAt(0) + index)
		])
	),
	...Object.fromEntries(Array.from({ length: 10 }, (_, index) => [`Digit${index}`, String(index)])),
	...Object.fromEntries(Array.from({ length: 24 }, (_, index) => [`F${index + 1}`, `F${index + 1}`])),
	/*
	 * The number pad has keys of its own. Its Enter is not the Enter above the
	 * Shift keys: the systems tell them apart, so a shortcut recorded on one
	 * does not fire on the other.
	 */
	...Object.fromEntries(Array.from({ length: 10 }, (_, index) => [`Numpad${index}`, `Numpad${index}`])),
	NumpadAdd: 'NumpadAdd',
	NumpadDecimal: 'NumpadDecimal',
	NumpadDivide: 'NumpadDivide',
	NumpadEnter: 'NumpadEnter',
	NumpadEqual: 'NumpadEqual',
	NumpadMultiply: 'NumpadMultiply',
	NumpadSubtract: 'NumpadSubtract'
};

/** How a named key is written on the screen. */
const KEY_LABELS: Readonly<Record<string, string>> = {
	ArrowUp: '↑',
	ArrowDown: '↓',
	ArrowLeft: '←',
	ArrowRight: '→',
	Comma: ',',
	Period: '.',
	Slash: '/',
	Backslash: '\\',
	Minus: '-',
	Equal: '=',
	Semicolon: ';',
	Quote: "'",
	BracketLeft: '[',
	BracketRight: ']',
	Backquote: '`',
	...Object.fromEntries(Array.from({ length: 10 }, (_, index) => [`Numpad${index}`, `Num ${index}`])),
	NumpadAdd: 'Num +',
	NumpadDecimal: 'Num .',
	NumpadDivide: 'Num /',
	NumpadEnter: 'Num Enter',
	NumpadEqual: 'Num =',
	NumpadMultiply: 'Num *',
	NumpadSubtract: 'Num -'
};

/** The names of the keys above, looked up without regard to case. */
const KEY_NAMES: Readonly<Record<string, string>> = Object.fromEntries(
	[...NAMED_KEYS].map((name) => [name.toUpperCase(), name])
);

/** A key as the desktop app spells it. `ctrl+shift+v` and `Ctrl+Shift+V` are one shortcut. */
function canonicalKey(token: string): string {
	const upper = token.toUpperCase();
	return KEY_NAMES[upper] ?? upper;
}

function isNamedKey(token: string): boolean {
	// The syntax also takes a printable character in place of a key's name, as in `Ctrl+,`.
	return (
		Object.hasOwn(KEY_NAMES, token.toUpperCase()) ||
		(token.length === 1 && token.charCodeAt(0) >= 0x20 && token.charCodeAt(0) < 0x7f)
	);
}

/**
 * Read an accelerator the way Copywraith stores it. Null when the text is not
 * one; the desktop app then names the problem when Settings is saved.
 */
export function parseAccelerator(accelerator: string, platform: string): ParsedShortcut | null {
	const tokens = accelerator.split('+').map((token) => token.trim());
	if (tokens.some((token) => token === '')) return null;

	const parsed: ParsedShortcut = { control: false, alt: false, shift: false, super: false, key: '' };
	for (const token of tokens) {
		const modifier = MODIFIERS[token.toLowerCase()];
		if (modifier !== undefined) {
			if (parsed.key !== '') return null;
			if (modifier === 'cmdOrCtrl') {
				if (platform === 'macos') parsed.super = true;
				else parsed.control = true;
			} else {
				parsed[modifier] = true;
			}
			continue;
		}
		if (parsed.key !== '' || !isNamedKey(token)) return null;
		parsed.key = canonicalKey(token);
	}

	return parsed.key === '' ? null : parsed;
}

/** The keys a shortcut may use on their own: they do not type, move or edit. */
const KEYS_THAT_WORK_ALONE: ReadonlySet<string> = new Set([
	...Array.from({ length: 24 }, (_, index) => `F${index + 1}`),
	'Insert',
	'PrintScreen',
	'ScrollLock'
]);

/** What the punctuation keys type on a US keyboard, without and with Shift. */
const US_CHARACTERS: Readonly<Record<string, readonly [string, string]>> = {
	Backquote: ['`', '~'],
	Backslash: ['\\', '|'],
	BracketLeft: ['[', '{'],
	BracketRight: [']', '}'],
	Comma: [',', '<'],
	Equal: ['=', '+'],
	Minus: ['-', '_'],
	Period: ['.', '>'],
	Quote: ["'", '"'],
	Semicolon: [';', ':'],
	Slash: ['/', '?']
};

/** Keys that sit at a letter's position. */
const LETTER_POSITIONS = /^Key[A-Z]$/;
/** The modifier keys, which only wait for the key they go with. */
const MODIFIER_CODES = /^(Shift|Control|Alt|Meta|OS)(Left|Right)$|^Fn$/;
/** Keys whose name in the accelerator syntax is where they sit on a US keyboard. */
const US_POSITIONS =
	/^(Key[A-Z]|Digit\d|Backquote|Backslash|BracketLeft|BracketRight|Comma|Equal|Minus|Period|Quote|Semicolon|Slash)$/;

/** The `KeyboardEvent.code` of each key name the accelerator syntax has. */
const CODE_OF: Readonly<Record<string, string>> = Object.fromEntries(
	Object.entries(CODES).map(([code, name]) => [name, code])
);

/*
 * What a key types depends on the keyboard layout, and the desktop app reads a
 * shortcut differently on each system:
 *
 * - macOS takes the key by its position, so `KeyY` is the key that sits where Y
 *   sits on a US keyboard, whatever is printed on it elsewhere.
 * - Windows and Linux take it by what it types, so `Y` is the key that types a
 *   Y. On a Swiss, German or Austrian keyboard that is the key printed Z, which
 *   sends the code `KeyY`.
 *
 * So a Mac stores the key's position and the others store the letter or the
 * character the key typed.
 */
const KEY_LETTERS_STORAGE = 'copywraith.key-letters';

/** What keys typed when their shortcuts were recorded on this Mac, by code. */
let keyLetters: Readonly<Record<string, string>> | null = null;
/** Told when a key typed something new, so that what is shown follows. */
const letterListeners = new Set<() => void>();

/** Call `listener` when a learned letter changes; the returned function stops that. */
export function onKeyLettersChanged(listener: () => void): () => void {
	letterListeners.add(listener);
	return () => {
		letterListeners.delete(listener);
	};
}

function readKeyLetters(storage: Pick<Storage, 'getItem'>): Readonly<Record<string, string>> {
	try {
		const parsed: unknown = JSON.parse(storage.getItem(KEY_LETTERS_STORAGE) ?? '{}');
		if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
		return Object.fromEntries(
			Object.entries(parsed).filter(
				(entry): entry is [string, string] =>
					typeof entry[1] === 'string' && /^[A-Z][A-Za-z0-9]*$/.test(entry[0]) && entry[1].length > 0
			)
		);
	} catch {
		return {};
	}
}

/** The browser's storage, or none where it is refused or does not exist. */
function browserStorage(): Pick<Storage, 'getItem' | 'setItem'> | undefined {
	try {
		return globalThis.localStorage;
	} catch {
		return undefined;
	}
}

function lettersTyped(): Readonly<Record<string, string>> {
	keyLetters ??= readKeyLetters(browserStorage() ?? { getItem: () => null });
	return keyLetters;
}

/**
 * Remember what a key typed, to show it on a Mac, where a key is taken by its
 * position: Settings would otherwise name it as a US keyboard does, and on a
 * Swiss keyboard `⇧⌘Y` is the key printed Z. Nothing is learned from a press
 * that types something else than the key's own character: with Option down, or
 * with Shift down for anything but a letter (`!` for 1, `:` for `;`). A digit
 * keeps its digit as its name on every layout, as it does on the other
 * systems. When a key typed what a US keyboard names it, what was learned
 * for it before is forgotten, for instance after the keyboard was changed.
 */
export function rememberKeyLetter(
	event: RecorderKey,
	platform: string,
	storage: Pick<Storage, 'getItem' | 'setItem'> = browserStorage() ?? { getItem: () => null, setItem: () => {} }
): void {
	if (platform !== 'macos' || event.altKey || !US_POSITIONS.test(event.code)) return;
	if (/^Digit\d$/.test(event.code)) return;
	const typed = event.key;
	if (typed.length !== 1 || typed.charCodeAt(0) < 0x20) return;
	const letterTyped = /^[a-z]$/i.test(typed);
	if (event.shiftKey && !(letterTyped && LETTER_POSITIONS.test(event.code))) return;

	const letter = letterTyped ? typed.toUpperCase() : typed;
	const letters = { ...readKeyLetters(storage) };
	if (letter === CODES[event.code]) delete letters[event.code];
	else letters[event.code] = letter;
	keyLetters = letters;
	for (const listener of letterListeners) listener();
	try {
		storage.setItem(KEY_LETTERS_STORAGE, JSON.stringify(keyLetters));
	} catch {
		// A full or refused storage costs the name on the key, not the shortcut.
	}
}

/** The letter or character a key typed when it was recorded, on a Mac. */
function letterTyped(key: string, platform: string): string | undefined {
	if (platform !== 'macos') return undefined;
	return lettersTyped()[CODE_OF[key] ?? key];
}

/**
 * The accelerator the way it is shown, with the symbols the status bar uses on
 * macOS (`⇧⌘V`) and names elsewhere (`Ctrl+Shift+V`). Text that is not an
 * accelerator is shown as it is stored.
 */
export function formatAccelerator(accelerator: string, platform: string): string {
	const stored = accelerator.trim();
	const parsed = parseAccelerator(stored, platform);
	if (!parsed) return stored;
	const key = letterTyped(parsed.key, platform) ?? KEY_LABELS[parsed.key] ?? parsed.key;

	if (platform === 'macos') {
		const symbols = `${parsed.control ? '⌃' : ''}${parsed.alt ? '⌥' : ''}${parsed.shift ? '⇧' : ''}${parsed.super ? '⌘' : ''}`;
		return symbols + key;
	}

	const names = [
		parsed.control && 'Ctrl',
		parsed.alt && 'Alt',
		parsed.shift && 'Shift',
		parsed.super && 'Super'
	].filter(Boolean);
	return [...names, key].join('+');
}

/** The modifier flags and the key of a key event, which is all the recorder reads. */
export type RecorderKey = Pick<
	KeyboardEvent,
	'code' | 'key' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey'
>;

/** What a key pressed while recording means for the shortcut. */
export type KeyRecording =
	| { state: 'shortcut'; accelerator: string }
	/** Only modifier keys are down so far; `pressed` shows them. */
	| { state: 'waiting'; pressed: string }
	/** This key cannot be a shortcut here. */
	| { state: 'unusable'; reason: 'keyboard' | 'unsupported' };

/** The modifiers of a key event, as the tokens of the accelerator syntax. */
function modifierTokens(event: RecorderKey, platform: string): string[] {
	const tokens: string[] = [];
	if (platform === 'macos') {
		if (event.metaKey) tokens.push('CmdOrCtrl');
		if (event.ctrlKey) tokens.push('Ctrl');
	} else if (event.ctrlKey) {
		tokens.push('CmdOrCtrl');
	}
	if (event.altKey) tokens.push('Alt');
	if (event.shiftKey) tokens.push('Shift');
	if (platform !== 'macos' && event.metaKey) tokens.push('Super');
	return tokens;
}

/** The modifier tokens the way `formatAccelerator` shows them, without a key. */
function shownModifiers(tokens: readonly string[], platform: string): string {
	if (platform !== 'macos') {
		const names = tokens.map((token) => (token === 'CmdOrCtrl' ? 'Ctrl' : token));
		return names.length === 0 ? '' : `${names.join('+')}+`;
	}
	const held = (token: string) => tokens.includes(token);
	return `${held('Ctrl') ? '⌃' : ''}${held('Alt') ? '⌥' : ''}${held('Shift') ? '⇧' : ''}${held('CmdOrCtrl') ? '⌘' : ''}`;
}

/**
 * The shortcut for the key that was pressed. `waiting` while only modifier keys
 * are down; `unusable` for a key that cannot be a shortcut here.
 */
export function recordKey(event: RecorderKey, platform: string): KeyRecording {
	const waiting: KeyRecording = {
		state: 'waiting',
		pressed: shownModifiers(modifierTokens(event, platform), platform)
	};
	const name = CODES[event.code];
	if (name === undefined) {
		return MODIFIER_CODES.test(event.code)
			? waiting
			: { state: 'unusable', reason: 'unsupported' };
	}
	const tokens = modifierTokens(event, platform);
	const recorded = (key: string): KeyRecording => ({ state: 'shortcut', accelerator: [...tokens, key].join('+') });

	// Function keys, digits and named keys are the same on every layout.
	if (!US_POSITIONS.test(event.code) || platform === 'macos') return recorded(name);

	const typed = event.key;
	if (LETTER_POSITIONS.test(event.code)) {
		if (/^[a-z]$/i.test(typed)) return recorded(typed.toUpperCase());
		// With Alt or AltGr down a letter key can type another character or start
		// a dead key: nothing is guessed then.
		if (event.altKey) return { state: 'unusable', reason: 'keyboard' };
		// A Cyrillic, Greek or Arabic layout: Windows names a key by where it sits.
		if (platform === 'windows') return recorded(name);
		return { state: 'unusable', reason: 'keyboard' };
	}

	// A digit keeps its position: on an AZERTY keyboard the digit needs Shift,
	// which is then part of the shortcut.
	if (/^Digit\d$/.test(event.code)) return recorded(name);

	// A punctuation key is stored under its US name, so it must have typed what
	// it types on a US keyboard.
	if (US_CHARACTERS[event.code].some((character) => character === typed)) return recorded(name);
	return { state: 'unusable', reason: 'keyboard' };
}

/** The modifier keys held in a key event, shown the way `formatAccelerator` shows them. */
export function modifiersHeld(event: RecorderKey, platform: string): string {
	return shownModifiers(modifierTokens(event, platform), platform);
}

/** Why a key cannot be recorded, in the user's words. */
export function unusableKeySentence(reason: 'keyboard' | 'unsupported'): string {
	return reason === 'keyboard'
		? 'That key cannot be a shortcut on this keyboard. Try other keys; Escape cancels.'
		: 'Copywraith cannot use that key. Try other keys; Escape cancels.';
}

/**
 * What is wrong with an accelerator before it is saved: a key that would be
 * taken away from every application, or the keys of an earlier action. Null
 * when the desktop app has to be asked.
 */
export function localShortcutProblem(
	accelerator: string,
	platform: string,
	earlier: ReadonlyArray<{ action: ShortcutActionId; accelerator: string }>
): ShortcutProblem | null {
	const parsed = parseAccelerator(accelerator, platform);
	if (!parsed) return null;
	if (!parsed.control && !parsed.alt && !parsed.super && !KEYS_THAT_WORK_ALONE.has(parsed.key)) {
		return { kind: 'bare_key' };
	}

	for (const other of earlier) {
		const keys = parseAccelerator(other.accelerator, platform);
		if (keys && sameKeys(keys, parsed)) return { kind: 'duplicate_of', action: other.action };
	}

	return null;
}

function sameKeys(a: ParsedShortcut, b: ParsedShortcut): boolean {
	return a.control === b.control && a.alt === b.alt && a.shift === b.shift && a.super === b.super && a.key === b.key;
}

/** The sentence under a shortcut field for a problem, in the user's words. */
export function shortcutProblemSentence(problem: ShortcutProblem, platform: string): string {
	switch (problem.kind) {
		case 'invalid':
			return 'Copywraith cannot read this shortcut. Click it and press the keys you want.';
		case 'bare_key':
			return platform === 'macos'
				? 'A letter or symbol without ⌘, ⌃ or ⌥ would stop that key in every app.'
				: 'A letter or symbol without Ctrl, Alt or Super would stop that key in every app.';
		case 'duplicate_of': {
			const label = SHORTCUT_ACTIONS.find((action) => action.id === problem.action)?.label;
			return label ? `Same keys as ${label}.` : 'Same keys as another shortcut.';
		}
		case 'refused':
			return 'The system did not take these keys. Another app probably uses them.';
	}
}
