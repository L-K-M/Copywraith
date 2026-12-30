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

	it('reuses downloaded bytes for a later download without creating another object URL', async () => {
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:x');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
		const fetchBlob = vi.fn().mockResolvedValue(new Blob(['bytes'], { type: 'image/png' }));
		const cache = createBlobCache(fetchBlob);
		await cache.acquireObjectUrl('/api/entries/b/blob');
		const direct = await cache.getBlob('/api/entries/b/blob');
		expect(await direct.text()).toBe('bytes');
		expect(fetchBlob).toHaveBeenCalledOnce();
	});

	it('drops a failed fetch so a later attempt tries again', async () => {
		const fetchBlob = vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce(new Blob(['ok']));
		const cache = createBlobCache(fetchBlob);
		await expect(cache.acquireObjectUrl('/api/entries/c/blob')).rejects.toThrow('offline');
		const blob = await cache.getBlob('/api/entries/c/blob');
		expect(await blob.text()).toBe('ok');
		expect(fetchBlob).toHaveBeenCalledTimes(2);
	});
});
