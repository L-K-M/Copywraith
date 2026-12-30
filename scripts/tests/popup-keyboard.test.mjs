import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const page = readFileSync(new URL('../../src/routes/+page.svelte', import.meta.url), 'utf8');
const script = page.slice(page.indexOf('>') + 1, page.indexOf('</script>'));
const keyboardSource = readFileSync(new URL('../../src/lib/util/keyboard.ts', import.meta.url), 'utf8');

globalThis.HTMLElement = class HTMLElement {};

class FakeElement extends globalThis.HTMLElement {
	constructor(tagName, attrs = {}) {
		super();
		this.tagName = tagName.toUpperCase();
		this.isContentEditable = false;
		this.attrs = attrs;
	}

	getAttribute(name) {
		return this.attrs[name.toLowerCase()] ?? null;
	}
}

function load(source, modules, bindings = {}) {
	const javascript = ts.transpileModule(source, {
		compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
	}).outputText;
	const exports = {};
	const require = (name) => {
		assert.ok(name in modules, `Unexpected import: ${name}`);
		return modules[name];
	};
	new Function('require', 'exports', ...Object.keys(bindings), javascript)(
		require, exports, ...Object.values(bindings)
	);
	return exports;
}

function createPopup() {
	const calls = {
		pasteSelected: 0,
		pastePlain: [],
		pasteAt: [],
		move: [],
		close: 0,
		reset: []
	};
	const store = {
		set() {},
		subscribe() {
			return () => {};
		}
	};
	const modules = {
		svelte: { onMount() {}, onDestroy() {} },
		'@tauri-apps/api/window': { getCurrentWindow: () => ({}) },
		'@tauri-apps/api/app': { onBackButtonPress: async () => ({ unregister: async () => {} }) },
		'@tauri-apps/api/event': { listen: async () => () => {} },
		'#lib/util/windowState.ts': { windowFocused: store },
		'#lib/util/notifications.ts': {
			notifications: store,
			notify() {}
		},
		'#lib/util/platform.ts': { platform: store, isMobile: store },
		'#lib/util/syncStatusStore.ts': { setSyncEndpointStatus() {} },
		'#lib/tauri.ts': { TauriService: {} },
		'#lib/util/shareImport.ts': {
			summarizeShareImport: () => ({ title: '', message: '', detail: '', notify: null })
		},
		'#lib/util/androidBack.ts': { resolveBackAction: () => 'none' },
		'#lib/util/mobileRefresh.ts': {
			planMobileRefresh: () => 'full',
			nextMobileRefreshFinishedAt: (_previous, _plan, _endpointState, now) => now
		},
		'#lib/windowManager.ts': {
			WindowManager: class {
				subscribeActivity() {
					return () => {};
				}
				close() {
					calls.close++;
				}
			},
			WindowActivitySource: { Snapshot: 'snapshot', Event: 'event' }
		},
		'#lib/util/clipboardStore.ts': {
			loadEntries: async () => {},
			moveSelection: (delta) => calls.move.push(delta),
			pasteSelectedEntry: () => {
				calls.pasteSelected++;
			},
			selectFirstEntry() {},
			entries: store,
			starredOnly: store,
			filterText: store,
			selectedEntry: () => ({ id: 'entry' }),
			selectEdge() {},
			pasteEntryAt: (index) => calls.pasteAt.push(index),
			pasteEntryPlaintext: (id) => calls.pastePlain.push(id),
			toggleStar() {},
			deleteEntry() {},
			resetSearchForPopup: (starred) => calls.reset.push(starred)
		}
	};
	modules['#lib/util/keyboard.ts'] = load(keyboardSource, {});
	const handlers = load(`${script}\nexport { handleGlobalKeydown };`, modules, {
		$state: (value) => value,
		$derived: (value) => value,
		$effect: () => {},
		$platform: 'macos',
		$isMobile: false,
		$filterText: '',
		$entries: []
	});
	return { calls, handle: handlers.handleGlobalKeydown };
}

function keyEvent(overrides = {}) {
	const event = {
		key: '',
		metaKey: false,
		ctrlKey: false,
		shiftKey: false,
		altKey: false,
		repeat: false,
		isComposing: false,
		defaultPrevented: false,
		prevented: 0,
		target: new FakeElement('BODY'),
		preventDefault() {
			event.prevented++;
			event.defaultPrevented = true;
		},
		stopPropagation() {},
		...overrides
	};
	return event;
}

test('Enter on a button or menu item is left to that control', () => {
	for (const target of [
		new FakeElement('BUTTON'),
		new FakeElement('BUTTON', { role: 'menuitem' }),
		new FakeElement('A', { href: '#' })
	]) {
		const popup = createPopup();
		const event = keyEvent({ key: 'Enter', target });
		popup.handle(event);
		assert.equal(popup.calls.pasteSelected, 0, target.tagName);
		assert.equal(event.prevented, 0, 'native button activation must not be cancelled');
	}
});

test('Shift+Enter on a focused control does not paste plain text', () => {
	const popup = createPopup();
	const event = keyEvent({ key: 'Enter', shiftKey: true, target: new FakeElement('BUTTON') });
	popup.handle(event);
	assert.deepEqual(popup.calls.pastePlain, []);
});

test('Enter on the list body still pastes the selected clip', () => {
	const popup = createPopup();
	const event = keyEvent({ key: 'Enter', target: new FakeElement('BODY') });
	popup.handle(event);
	assert.equal(popup.calls.pasteSelected, 1);
	assert.equal(event.prevented, 1);
});

test('Mod+digit works while the filter field or a checkbox is focused', () => {
	const filter = createPopup();
	const inFilter = keyEvent({
		key: '1',
		metaKey: true,
		target: new FakeElement('INPUT', { type: 'text' })
	});
	filter.handle(inFilter);
	assert.deepEqual(filter.calls.pasteAt, [0]);

	const checkbox = createPopup();
	const onCheckbox = keyEvent({
		key: '2',
		metaKey: true,
		target: new FakeElement('INPUT', { type: 'checkbox' })
	});
	checkbox.handle(onCheckbox);
	assert.deepEqual(checkbox.calls.pasteAt, [1]);
});

test('a focused button keeps list arrows, Mod shortcuts and type-to-filter', () => {
	const popup = createPopup();
	const star = new FakeElement('BUTTON');

	const arrow = keyEvent({ key: 'ArrowDown', target: star });
	popup.handle(arrow);
	assert.deepEqual(popup.calls.move, [1]);
	assert.equal(arrow.prevented, 1);

	const mod2 = keyEvent({ key: '2', metaKey: true, target: star });
	popup.handle(mod2);
	assert.deepEqual(popup.calls.pasteAt, [1]);

	const typing = keyEvent({ key: 'f', target: star });
	popup.handle(typing);
	assert.equal(typing.prevented, 1);

	const enter = keyEvent({ key: 'Enter', target: star });
	popup.handle(enter);
	assert.equal(popup.calls.pasteSelected, 0);
	assert.equal(enter.prevented, 0, 'Enter must activate the focused button');
});

test('arrow-key controls keep their own arrows', () => {
	const popup = createPopup();
	for (const target of [
		new FakeElement('INPUT', { type: 'radio' }),
		new FakeElement('DIV', { role: 'menuitem' }),
		new FakeElement('DIV', { role: 'tab' })
	]) {
		const event = keyEvent({ key: 'ArrowDown', target });
		popup.handle(event);
		assert.equal(event.prevented, 0, target.tagName);
	}
	assert.deepEqual(popup.calls.move, []);
});

test('typing on the list starts filtering instead of pasting or moving', () => {
	const popup = createPopup();
	const event = keyEvent({ key: 'f', target: new FakeElement('BODY') });
	popup.handle(event);
	assert.equal(event.prevented, 1);
	assert.equal(popup.calls.pasteSelected, 0);
	assert.deepEqual(popup.calls.move, []);
});

test('composition and held AltGr input are not treated as shortcuts', () => {
	const composing = createPopup();
	const composingEvent = keyEvent({ key: 'Enter', isComposing: true });
	composing.handle(composingEvent);
	assert.equal(composing.calls.pasteSelected, 0);
	assert.equal(composingEvent.prevented, 0);

	const altGr = createPopup();
	const altGrEvent = keyEvent({ key: '@', ctrlKey: true, altKey: true });
	altGr.handle(altGrEvent);
	assert.equal(altGrEvent.prevented, 0);
});

test('? opens the shortcut sheet so the next Escape closes it, not the popup', () => {
	const popup = createPopup();
	const help = keyEvent({ key: '?' });
	popup.handle(help);
	assert.equal(help.prevented, 1);

	const escape = keyEvent({ key: 'Escape' });
	popup.handle(escape);
	assert.equal(popup.calls.close, 0);

	popup.handle(keyEvent({ key: 'Escape' }));
	assert.equal(popup.calls.close, 1);
});
