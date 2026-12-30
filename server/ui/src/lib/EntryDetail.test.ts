import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import EntryDetail from './EntryDetail.svelte';
import type { EntryResponse } from './types';

function entry(overrides: Partial<EntryResponse> = {}): EntryResponse {
	return {
		id: '01JENTRY000000000000000000',
		content_type: 'text',
		text_content: 'hello',
		flavors: { text_plain: 'hello' },
		blob_hash: null,
		blob_size: null,
		source_app: null,
		starred: false,
		sensitive: false,
		created_at: '2026-01-01T00:00:00Z',
		updated_at: '2026-01-01T00:00:00Z',
		blob_url: null,
		...overrides
	};
}

function renderDetail(value: EntryResponse): string {
	return render(EntryDetail, {
		props: { entry: value, onclose: () => {}, ondownload: () => {} }
	}).body;
}

beforeEach(() => {
	vi.stubGlobal('document', { removeEventListener: () => {}, addEventListener: () => {} });
});
afterEach(() => vi.unstubAllGlobals());

describe('EntryDetail', () => {
	it('renders duplicate file paths without an each-key crash', () => {
		const body = renderDetail(
			entry({
				content_type: 'file',
				text_content: '/tmp/same.txt\n/tmp/same.txt',
				flavors: { file_list: ['/tmp/same.txt', '/tmp/same.txt'] },
				blob_url: '/api/entries/x/blob'
			})
		);
		expect(body.match(/\/tmp\/same\.txt/g)?.length).toBeGreaterThanOrEqual(2);
	});

	it('uses a plain button group with aria-pressed for format choices', () => {
		const body = renderDetail(
			entry({
				content_type: 'html',
				text_content: '<b>hi</b>',
				flavors: { text_plain: 'hi', text_html: '<b>hi</b>' }
			})
		);
		expect(body).toContain('role="group"');
		expect(body).toContain('aria-label="Text format"');
		expect(body).toMatch(/aria-pressed="true"/);
		expect(body).toMatch(/aria-pressed="false"/);
		expect(body).not.toContain('role="tablist"');
		expect(body).not.toContain('aria-selected');
	});
});
