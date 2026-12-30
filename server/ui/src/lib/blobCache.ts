import * as api from './api';

interface ObjectUrlEntry {
	url: string;
	refs: number;
}

export interface BlobCache {
	/** Fetch bytes for a blob URL, sharing one request between callers. */
	getBlob(blobUrl: string): Promise<Blob>;
	/** Get a shared object URL for a blob. The caller must release it. */
	acquireObjectUrl(blobUrl: string): Promise<string>;
	releaseObjectUrl(blobUrl: string): void;
}

export function createBlobCache(fetchBlob: (blobUrl: string) => Promise<Blob>): BlobCache {
	const blobPromises = new Map<string, Promise<Blob>>();
	const objectUrls = new Map<string, ObjectUrlEntry>();

	function getBlob(blobUrl: string): Promise<Blob> {
		let pending = blobPromises.get(blobUrl);
		if (!pending) {
			pending = fetchBlob(blobUrl).catch((error) => {
				blobPromises.delete(blobUrl);
				throw error;
			});
			blobPromises.set(blobUrl, pending);
		}
		return pending;
	}

	async function acquireObjectUrl(blobUrl: string): Promise<string> {
		const existing = objectUrls.get(blobUrl);
		if (existing) {
			existing.refs += 1;
			return existing.url;
		}
		const blob = await getBlob(blobUrl);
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

	return { getBlob, acquireObjectUrl, releaseObjectUrl };
}

export const blobCache = createBlobCache((blobUrl) => api.fetchBlob(blobUrl));
