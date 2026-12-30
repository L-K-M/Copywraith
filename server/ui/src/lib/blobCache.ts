import * as api from './api';

interface ObjectUrlEntry {
	url: string;
	refs: number;
}

export interface BlobCache {
	/**
	 * Reuse a blob that is already loaded or on its way, otherwise fetch it
	 * without keeping the bytes in the cache (downloads must not retain data).
	 */
	borrowBlob(blobUrl: string): Promise<Blob>;
	/** Get a shared object URL for a blob. The caller must release it. */
	acquireObjectUrl(blobUrl: string): Promise<string>;
	releaseObjectUrl(blobUrl: string): void;
	/** Revoke every object URL and forget all cached bytes (Lock / expiry). */
	clear(): void;
}

export function createBlobCache(fetchBlob: (blobUrl: string) => Promise<Blob>): BlobCache {
	const blobPromises = new Map<string, Promise<Blob>>();
	const objectUrls = new Map<string, ObjectUrlEntry>();

	function startFetch(blobUrl: string): Promise<Blob> {
		let pending = blobPromises.get(blobUrl);
		if (pending) return pending;
		pending = fetchBlob(blobUrl).catch((error) => {
			if (blobPromises.get(blobUrl) === pending) blobPromises.delete(blobUrl);
			throw error;
		});
		blobPromises.set(blobUrl, pending);
		return pending;
	}

	function borrowBlob(blobUrl: string): Promise<Blob> {
		const existing = blobPromises.get(blobUrl);
		if (existing) return existing;
		return fetchBlob(blobUrl);
	}

	async function acquireObjectUrl(blobUrl: string): Promise<string> {
		const existing = objectUrls.get(blobUrl);
		if (existing) {
			existing.refs += 1;
			return existing.url;
		}
		const blob = await startFetch(blobUrl);
		const raced = objectUrls.get(blobUrl);
		if (raced) {
			raced.refs += 1;
			return raced.url;
		}
		const entry: ObjectUrlEntry = { url: URL.createObjectURL(blob), refs: 1 };
		objectUrls.set(blobUrl, entry);
		return entry.url;
	}

	function releaseObjectUrl(blobUrl: string): void {
		const entry = objectUrls.get(blobUrl);
		if (!entry) return;
		entry.refs -= 1;
		if (entry.refs > 0) return;
		URL.revokeObjectURL(entry.url);
		objectUrls.delete(blobUrl);
		blobPromises.delete(blobUrl);
	}

	function clear(): void {
		for (const entry of objectUrls.values()) {
			URL.revokeObjectURL(entry.url);
		}
		objectUrls.clear();
		blobPromises.clear();
	}

	return { borrowBlob, acquireObjectUrl, releaseObjectUrl, clear };
}

export const blobCache = createBlobCache((blobUrl) => api.fetchBlob(blobUrl));
