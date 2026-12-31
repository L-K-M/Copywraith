import { describe, expect, it, vi } from 'vitest';
import type { EntryResponse } from './types';
import {
	basename,
	blobFilename,
	buildDownloadPlan,
	canDownloadEntry,
	extensionFromMime,
	hasMaskedSensitiveText,
	mimeFromFilename,
	textDownloadSpec
} from './download';

function entry(overrides: Partial<EntryResponse>): EntryResponse {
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

describe('download eligibility', () => {
	it('refuses masked sensitive text but allows text and blob entries', () => {
		expect(canDownloadEntry(entry({ sensitive: true }))).toBe(false);
		expect(hasMaskedSensitiveText(entry({ sensitive: true }))).toBe(true);
		expect(canDownloadEntry(entry({}))).toBe(true);
		expect(canDownloadEntry(entry({ content_type: 'file', blob_url: '/api/entries/x/blob', sensitive: true }))).toBe(true);
		expect(canDownloadEntry(entry({ content_type: 'file', blob_url: '/api/entries/x/blob' }))).toBe(true);
		expect(canDownloadEntry(entry({ text_content: null, flavors: {} }))).toBe(false);
	});

	it('builds text download extensions and MIME types', () => {
		expect(textDownloadSpec(entry({}))).toEqual({
			filename: 'clipboard-01JENTRY.txt',
			mime: 'text/plain',
			text: 'hello'
		});
		expect(textDownloadSpec(entry({ content_type: 'html', flavors: { text_html: '<b>hi</b>' }, text_content: '<b>hi</b>' }))).toMatchObject({
			filename: 'clipboard-01JENTRY.html',
			mime: 'text/html'
		});
		expect(textDownloadSpec(entry({ content_type: 'rtf', flavors: { text_rtf: '{\\rtf1 hi}' }, text_content: '{\\rtf1 hi}' }))).toMatchObject({
			filename: 'clipboard-01JENTRY.rtf',
			mime: 'application/rtf'
		});
		expect(textDownloadSpec(entry({ sensitive: true }))).toBeNull();
	});
});

describe('blob filenames and MIME', () => {
	it('uses the basename of the copied file and falls back safely', () => {
		expect(
			blobFilename(
				entry({ content_type: 'file', flavors: { file_list: ['/home/user/report.pdf'] } }),
				'application/octet-stream'
			)
		).toBe('report.pdf');
		expect(blobFilename(entry({ content_type: 'file', text_content: 'C:\\Temp\\note.txt' }), 'application/octet-stream')).toBe('note.txt');
		expect(
			blobFilename(
				entry({ content_type: 'file', sensitive: true, flavors: { file_list: ['ENC:****'] }, text_content: 'ENC:****' }),
				'application/octet-stream'
			)
		).toBe('clipboard-01JENTRY.bin');
		expect(blobFilename(entry({ content_type: 'image' }), 'image/jpeg')).toBe('clipboard-01JENTRY.jpg');
		expect(blobFilename(entry({ content_type: 'image' }), 'image/webp')).toBe('clipboard-01JENTRY.webp');
		expect(basename('/a/b/c.txt')).toBe('c.txt');
		expect(extensionFromMime('image/png')).toBe('png');
		expect(extensionFromMime('application/x-unknown')).toBe('png');
		expect(mimeFromFilename('Report.PDF')).toBe('application/pdf');
		expect(mimeFromFilename('no-extension')).toBeNull();
	});

	it('fetches file bytes and assigns a MIME type from the filename', async () => {
		const fetchBlob = vi.fn().mockResolvedValue(new Blob(['bytes'], { type: 'application/octet-stream' }));
		const plan = await buildDownloadPlan(
			entry({ content_type: 'file', blob_url: '/api/entries/x/blob', flavors: { file_list: ['/tmp/notes.txt'] } }),
			fetchBlob
		);
		expect(fetchBlob).toHaveBeenCalledWith('/api/entries/x/blob');
		expect(plan.filename).toBe('notes.txt');
		expect(plan.blob.type).toBe('text/plain');
		expect(await plan.blob.text()).toBe('bytes');
	});

	it('falls back to image/png when an image blob has no MIME type', async () => {
		const plan = await buildDownloadPlan(
			entry({ content_type: 'image', blob_url: '/api/entries/x/blob' }),
			async () => new Blob(['img'])
		);
		expect(plan.filename).toBe('clipboard-01JENTRY.png');
		expect(plan.blob.type).toBe('image/png');
	});

	it('refuses masked sensitive text and empty entries', async () => {
		await expect(buildDownloadPlan(entry({ sensitive: true }), async () => new Blob())).rejects.toThrow(
			'Sensitive entries are masked'
		);
		await expect(
			buildDownloadPlan(entry({ text_content: null, flavors: {} }), async () => new Blob())
		).rejects.toThrow('no downloadable content');
	});
});
