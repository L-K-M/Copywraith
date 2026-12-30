import { afterEach, describe, expect, it, vi } from 'vitest';
import { createBlobCache } from './blobCache';

afterEach(() => vi.restoreAllMocks());

describe('blob cache', () => {
	it('shares one fetch and one object URL until every holder releases it', async () => {
		const create = vi.spyOn(URL, 'createObjectURL').mockReturnValueOnce('blob:one').mockReturnValueOnce('blob:two');
		const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
		const fetchBlob = vi.fn().mockResolvedValue(new Blob(['img']));
		const cache = createBlobCache(fetchBlob);

		const [first, second] = await Promise.all([
			cache.acquireObjectUrl('/api/entries/a/blob'),
			cache.acquireObjectUrl('/api/entries/a/blob')
		]);
		expect(first).toBe('blob:one');
		expect(second).toBe('blob:one');
		expect(fetchBlob).toHaveBeenCalledOnce();
		expect(create).toHaveBeenCalledOnce();

		cache.releaseObjectUrl('/api/entries/a/blob');
		expect(revoke).not.toHaveBeenCalled();
		const again = await cache.acquireObjectUrl('/api/entries/a/blob');
		expect(again).toBe('blob:one');
		expect(fetchBlob).toHaveBeenCalledOnce();

		cache.releaseObjectUrl('/api/entries/a/blob');
		cache.releaseObjectUrl('/api/entries/a/blob');
		expect(revoke).toHaveBeenCalledWith('blob:one');

		await cache.acquireObjectUrl('/api/entries/a/blob');
		expect(fetchBlob).toHaveBeenCalledTimes(2);
		expect(create).toHaveBeenCalledTimes(2);
	});

	it('reuses loaded bytes for a download without storing bytes fetched only for a download', async () => {
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:x');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
		const fetchBlob = vi.fn().mockResolvedValue(new Blob(['bytes'], { type: 'image/png' }));
		const cache = createBlobCache(fetchBlob);

		// A download first borrows without an existing entry; nothing is retained.
		const first = await cache.borrowBlob('/api/entries/b/blob');
		expect(await first.text()).toBe('bytes');
		const again = await cache.borrowBlob('/api/entries/b/blob');
		expect(await again.text()).toBe('bytes');
		expect(fetchBlob).toHaveBeenCalledTimes(2);

		// Once a row has loaded the blob, the download reuses that promise.
		await cache.acquireObjectUrl('/api/entries/b/blob');
		const reused = await cache.borrowBlob('/api/entries/b/blob');
		expect(await reused.text()).toBe('bytes');
		expect(fetchBlob).toHaveBeenCalledTimes(3);
	});

	it('drops a failed fetch so a later attempt tries again', async () => {
		const fetchBlob = vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce(new Blob(['ok']));
		const cache = createBlobCache(fetchBlob);
		await expect(cache.acquireObjectUrl('/api/entries/c/blob')).rejects.toThrow('offline');
		const blob = await cache.borrowBlob('/api/entries/c/blob');
		expect(await blob.text()).toBe('ok');
		expect(fetchBlob).toHaveBeenCalledTimes(2);
	});

	it('clear revokes every shared object URL and empties the cache', async () => {
		const create = vi.spyOn(URL, 'createObjectURL').mockReturnValueOnce('blob:a').mockReturnValueOnce('blob:b');
		const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
		const fetchBlob = vi.fn().mockResolvedValue(new Blob(['img']));
		const cache = createBlobCache(fetchBlob);
		await cache.acquireObjectUrl('/api/entries/d/blob');
		await cache.acquireObjectUrl('/api/entries/e/blob');
		expect(create).toHaveBeenCalledTimes(2);

		cache.clear();
		expect(revoke.mock.calls.map(([url]) => url)).toEqual(['blob:a', 'blob:b']);

		await cache.acquireObjectUrl('/api/entries/d/blob');
		expect(fetchBlob).toHaveBeenCalledTimes(3);
	});
});
