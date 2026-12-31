import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../../src/lib/util/clipboardStore.ts', import.meta.url), 'utf8');

function makeStore(initial) {
	let value = initial;
	const subscribers = new Set();
	return {
		set(next) {
			value = next;
			for (const subscriber of subscribers) subscriber(value);
		},
		update(update) {
			this.set(update(value));
		},
		subscribe(subscriber) {
			subscribers.add(subscriber);
			subscriber(value);
			return () => subscribers.delete(subscriber);
		}
	};
}

function loadStore({ getEntries, setEntrySensitive, isMobile = false } = {}) {
	const requests = [];
	const notifications = [];
	const modules = {
		'svelte/store': {
			writable: (initial) => makeStore(initial),
			get: (store) => {
				let value;
				const unsubscribe = store.subscribe((next) => {
					value = next;
				});
				unsubscribe();
				return value;
			}
		},
		'#lib/tauri.ts': {
			TauriService: {
				getEntries: async (options) => {
					requests.push(options);
					return getEntries ? getEntries(options) : [];
				},
				...(setEntrySensitive && {
					setEntrySensitive: async (id, sensitive) => setEntrySensitive(id, sensitive)
				})
			}
		},
		'#lib/util/platform.ts': { isMobile: makeStore(isMobile) },
		'#lib/util/notifications.ts': {
			notify: (type, message) => notifications.push({ type, message })
		}
	};
	const exports = {};
	const require = (name) => {
		assert.ok(name in modules, `Unexpected import: ${name}`);
		return modules[name];
	};
	new Function('require', 'module', 'exports', ts.transpileModule(source, {
		compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS }
	}).outputText)(require, exports, exports);
	return { ...exports, requests, notifications };
}

const read = (store, key) => {
	let value;
	store[key].subscribe((next) => {
		value = next;
	})();
	return value;
};

const entries = (count, start = 0) =>
	Array.from({ length: count }, (_, index) => ({
		id: `entry-${start + index}`,
		content_type: 'text',
		preview: `entry ${start + index}`,
		full_text: null,
		full_text_truncated: false,
		has_image: false,
		starred: false,
		sensitive: false,
		created_at: '2026-01-01T00:00:00Z',
		updated_at: '2026-01-01T00:00:00Z',
		source_app: null
	}));

test('an exact page of entries does not claim there is another page', async () => {
	const all = entries(100);
	const store = loadStore({
		getEntries: ({ limit, offset }) => all.slice(offset, offset + limit)
	});
	await store.loadEntries();
	assert.equal(store.requests[0].limit, 101);
	let list;
	store.entries.subscribe((value) => { list = value; })();
	assert.equal(list.length, 100);
	let more;
	store.hasMoreEntries.subscribe((value) => { more = value; })();
	assert.equal(more, false);
});

test('loading more keeps 100-row pages and stops when the last page is short', async () => {
	const all = entries(150);
	const store = loadStore({
		getEntries: ({ limit, offset }) => all.slice(offset, offset + limit)
	});
	await store.loadEntries();
	let list;
	store.entries.subscribe((value) => { list = value; })();
	let more;
	store.hasMoreEntries.subscribe((value) => { more = value; })();
	assert.equal(list.length, 100);
	assert.equal(more, true);
	assert.equal(store.requests[0].limit, 101);

	await store.loadMoreEntries();
	store.entries.subscribe((value) => { list = value; })();
	store.hasMoreEntries.subscribe((value) => { more = value; })();
	assert.equal(store.requests[1].limit, 101);
	assert.equal(store.requests[1].offset, 100);
	assert.equal(list.length, 150);
	assert.equal(more, false);
});

test('a failed background refresh for the same query keeps rows, selection and reports a toast', async () => {
	let fail = false;
	const all = entries(5);
	const store = loadStore({
		getEntries: ({ offset }) => {
			if (fail) throw new Error('invented load failure');
			return all.slice(offset);
		}
	});
	await store.loadEntries();
	store.selectEntry('entry-2');

	fail = true;
	const logError = console.error;
	console.error = () => {};
	try {
		await store.loadEntries();
	} finally {
		console.error = logError;
	}
	assert.equal(read(store, 'entries').length, 5);
	assert.equal(read(store, 'selectedEntryId'), 'entry-2');
	assert.equal(read(store, 'loadError'), false);
	assert.deepEqual(store.notifications, [
		{ type: 'error', message: 'Failed to load clipboard entries' }
	]);
});

test('a failed load for a new query clears stale rows and shows the error state', async () => {
	let fail = false;
	const all = entries(5);
	const store = loadStore({
		getEntries: ({ offset }) => {
			if (fail) throw new Error('invented load failure');
			return all.slice(offset);
		}
	});
	await store.loadEntries();
	store.filterText.set('new query');
	fail = true;
	const logError = console.error;
	console.error = () => {};
	try {
		await store.loadEntries();
	} finally {
		console.error = logError;
	}
	assert.deepEqual(read(store, 'entries'), []);
	assert.equal(read(store, 'selectedEntryId'), null);
	assert.equal(read(store, 'loadError'), true);
	assert.equal(store.notifications.length, 0);

	fail = false;
	await store.loadEntries();
	assert.equal(read(store, 'loadError'), false);
	assert.equal(read(store, 'entries').length, 5);
});

test('marking sensitivity keeps the approximate-search flag of the row', async () => {
	const all = entries(3).map((entry, index) =>
		index === 1 ? { ...entry, approximate_search: true } : entry
	);
	const store = loadStore({
		getEntries: () => all,
		// The backend's sensitive-update projection hard-codes the flag to false;
		// the store must keep the flag the list query had set on the row.
		setEntrySensitive: async (id, sensitive) => {
			const row = all.find((entry) => entry.id === id);
			return { ...row, sensitive, approximate_search: false };
		}
	});
	await store.loadEntries();

	const ok = await store.setEntrySensitive('entry-1', true);
	assert.equal(ok, true);

	const list = read(store, 'entries');
	assert.equal(list[1].sensitive, true);
	assert.equal(list[1].approximate_search, true);
	assert.equal(list[0].approximate_search, undefined);
	assert.equal(list[2].sensitive, false);
});

test('clearing filters reloads immediately with the expected options', async () => {
	const store = loadStore({ getEntries: () => [] });
	store.filterText.set('zzzz');
	store.starredOnly.set(true);
	store.clearFilter();
	await new Promise((resolve) => setTimeout(resolve, 0));
	assert.equal(store.requests.at(-1).search, undefined);
	assert.equal(store.requests.at(-1).starred_only, true);

	store.filterText.set('zzzz');
	store.showAllEntries();
	await new Promise((resolve) => setTimeout(resolve, 0));
	assert.equal(store.requests.at(-1).search, undefined);
	assert.equal(store.requests.at(-1).starred_only, false);
});
