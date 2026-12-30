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
	NumpadEnter: 'Enter',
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
	...Object.fromEntries(Array.from({ length: 24 }, (_, index) => [`F${index + 1}`, `F${index + 1}`]))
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

/**
 * The accelerator the way it is shown, with the symbols the status bar uses on
 * macOS (`⌘⇧V`) and names elsewhere (`Ctrl+Shift+V`). Text that is not an
 * accelerator is shown as it is stored.
 */
export function formatAccelerator(accelerator: string, platform: string): string {
	const stored = accelerator.trim();
	const parsed = parseAccelerator(stored, platform);
	if (!parsed) return stored;

	if (platform === 'macos') {
		const symbols = `${parsed.control ? '⌃' : ''}${parsed.alt ? '⌥' : ''}${parsed.shift ? '⇧' : ''}${parsed.super ? '⌘' : ''}`;
		return symbols + (KEY_LABELS[parsed.key] ?? parsed.key);
	}

	const names = [
		parsed.control && 'Ctrl',
		parsed.alt && 'Alt',
		parsed.shift && 'Shift',
		parsed.super && 'Super'
	].filter(Boolean);
	return [...names, KEY_LABELS[parsed.key] ?? parsed.key].join('+');
}

/** The modifier flags of a key event, which is all the recorder reads. */
export type RecorderKey = Pick<
	KeyboardEvent,
	'code' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey'
>;

/**
 * The accelerator for a key that was pressed, or null while only modifier keys
 * are held and for a key Copywraith cannot use.
 */
export function acceleratorFromEvent(event: RecorderKey, platform: string): string | null {
	const key = CODES[event.code];
	if (key === undefined) return null;

	const parts: string[] = [];
	if (platform === 'macos') {
		if (event.metaKey) parts.push('CmdOrCtrl');
		if (event.ctrlKey) parts.push('Ctrl');
	} else if (event.ctrlKey) {
		parts.push('CmdOrCtrl');
	}
	if (event.altKey) parts.push('Alt');
	if (event.shiftKey) parts.push('Shift');
	if (platform !== 'macos' && event.metaKey) parts.push('Super');

	return [...parts, key].join('+');
}

/**
 * The modifiers held in a key event, shown the way `formatAccelerator` shows
 * them, for example `⇧⌘` on a Mac. It is the answer for any main key, so one is
 * lent to `acceleratorFromEvent` and taken off again.
 */
export function modifiersHeld(event: RecorderKey, platform: string): string {
	// A KeyboardEvent keeps its flags behind getters, which a spread would drop.
	const held: RecorderKey = {
		code: 'KeyZ',
		metaKey: event.metaKey,
		ctrlKey: event.ctrlKey,
		altKey: event.altKey,
		shiftKey: event.shiftKey
	};
	const accelerator = acceleratorFromEvent(held, platform);
	return accelerator === null ? '' : formatAccelerator(accelerator, platform).slice(0, -1);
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
	if (!parsed.control && !parsed.alt && !parsed.super) return { kind: 'bare_key' };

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
				? 'A key without ⌘, ⌃ or ⌥ would stop that key in every app.'
				: 'A key without Ctrl, Alt or Super would stop that key in every app.';
		case 'duplicate_of': {
			const label = SHORTCUT_ACTIONS.find((action) => action.id === problem.action)?.label;
			return label ? `Same keys as ${label}.` : 'Same keys as another shortcut.';
		}
		case 'refused':
			return 'The system did not take these keys. Another app probably uses them.';
	}
}
