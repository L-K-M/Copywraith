import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import EntryRow from './EntryRow.svelte';
import type { EntryResponse } from './types';

function entry(overrides: Partial<EntryResponse> = {}): EntryResponse {
	return {
		id: '01JENTRY000000000000000000',
		content_type: 'text',
		text_content: 'hello there',
		flavors: { text_plain: 'hello there' },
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

function renderRow(value: EntryResponse) {
	return render(EntryRow, {
		props: {
			entry: value,
			onstar: () => {},
			onview: () => {},
			ondownload: () => {},
			ondelete: () => {}
		}
	}).body;
}

describe('EntryRow', () => {
	it('shows a note for an unreadable entry and keeps only Delete visible', () => {
		const body = renderRow(entry({ unreadable: true, text_content: null, flavors: null }));
		expect(body.replace(/&#39;|&#x27;/g, "'")).toContain("This entry can't be decrypted.");
		expect(body).toMatch(/aria-label="Delete"/);
		expect(body).not.toMatch(/aria-label="View"/);
		expect(body).not.toMatch(/aria-label="Download"/);
		expect(body).not.toContain('hello there');
	});

	it('still renders the normal preview and actions for a readable entry', () => {
		const body = renderRow(entry());
		expect(body).toContain('hello there');
		expect(body).toMatch(/aria-label="View"/);
		expect(body).toMatch(/aria-label="Download"/);
		expect(body).toMatch(/aria-label="Delete"/);
		expect(body).not.toContain("can't be decrypted");
	});
});
