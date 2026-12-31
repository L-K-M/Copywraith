import { blobCache } from './blobCache';

export interface EntryImage {
	/** Object URL for the fetched blob, or null while loading / on failure. */
	readonly objectUrl: string | null;
	/** True when there is no fetchable URL, or the fetch definitively failed. */
	readonly failed: boolean;
}

/**
 * Fetch an entry's image blob and expose it as an object URL, revoking it when
 * the entry changes or the component is destroyed.
 *
 * `getBlobUrl` and `getActive` are getters rather than plain values so the
 * caller's reactive reads happen inside this module. `getActive` lets a row
 * wait until it is near the viewport before downloading the image. The
 * object URL is shared through `blobCache`, so opening the detail dialog or
 * downloading the same image reuses the bytes already fetched.
 *
 * The `$derived` here is load-bearing, not stylistic. Reading `entry.blob_url`
 * directly inside the effect makes the effect re-run whenever the prop object is
 * reassigned — which happens on every list refresh, i.e. after every star toggle
 * — revoking the object URL and re-downloading every image on the page. A
 * derived only notifies when its value actually changes, so an unchanged URL
 * string is a no-op. Keep the derived if this is refactored again.
 */
export function createEntryImage(
	getBlobUrl: () => string | null,
	getActive: () => boolean = () => true
): EntryImage {
	const blobUrl = $derived(getBlobUrl());
	const active = $derived(getActive());

	let objectUrl = $state<string | null>(null);
	let failed = $state(false);

	$effect(() => {
		const url = blobUrl;
		const shouldLoad = active;
		let disposed = false;
		let heldUrl: string | null = null;

		objectUrl = null;
		failed = false;

		if (!url) {
			// An image entry with no blob_url has nothing to wait for. Without
			// this both callers sit on their loading branch forever, because
			// neither objectUrl nor failed ever transitions.
			failed = true;
			return;
		}

		if (!shouldLoad) return;

		blobCache
			.acquireObjectUrl(url)
			.then((fetched) => {
				if (disposed) {
					blobCache.releaseObjectUrl(url);
					return;
				}
				heldUrl = url;
				objectUrl = fetched;
			})
			.catch(() => {
				if (!disposed) {
					failed = true;
				}
			});

		return () => {
			disposed = true;
			if (heldUrl) {
				blobCache.releaseObjectUrl(heldUrl);
				heldUrl = null;
			}
		};
	});

	return {
		get objectUrl() {
			return objectUrl;
		},
		get failed() {
			return failed;
		}
	};
}
