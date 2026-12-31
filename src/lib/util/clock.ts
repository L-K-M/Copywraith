import { readable } from 'svelte/store';

/** How often the shared clock advances. */
const TICK_MS = 30_000;

/**
 * A single clock shared by every component that renders a relative time.
 *
 * Relative labels ("now", "5m", "3h") used to be computed once at render and
 * then never again, so a row that said "now" kept saying "now" until something
 * else forced a re-render. Subscribing to this store makes those labels age
 * correctly.
 *
 * One interval serves the whole list rather than one timer per row, and
 * `readable`'s start/stop contract means the interval only runs while something
 * is actually subscribed — it stops when the popup is hidden or destroyed.
 */
export const now = readable(Date.now(), (set) => {
	const handle = setInterval(() => set(Date.now()), TICK_MS);
	return () => clearInterval(handle);
});

/** How entries older than 30 days are labelled. */
export enum RelativeTimeStyle {
	/** A locale date, e.g. "9/28/2026". */
	Date = 'date',
	/** Months or years, e.g. "5mo" or "2y", for a column too narrow for a date. */
	Compact = 'compact'
}

const DAYS_PER_MONTH = 30;
const DAYS_PER_YEAR = 365;

/**
 * Format `dateStr` as a short age relative to `nowMs`.
 *
 * Anything older than 30 days is labelled according to `style`. Returns an
 * em dash rather than "NaN" for an unparseable timestamp.
 */
export function formatRelativeTime(
	dateStr: string,
	nowMs: number,
	style: RelativeTimeStyle = RelativeTimeStyle.Date
): string {
	const timestamp = new Date(dateStr).getTime();
	if (Number.isNaN(timestamp)) return '—';

	// Clock skew between devices can put a synced entry slightly in the future.
	const diffSec = Math.max(0, Math.floor((nowMs - timestamp) / 1000));
	const diffMin = Math.floor(diffSec / 60);
	const diffHour = Math.floor(diffMin / 60);
	const diffDay = Math.floor(diffHour / 24);

	if (diffSec < 60) return 'now';
	if (diffMin < 60) return `${diffMin}m`;
	if (diffHour < 24) return `${diffHour}h`;
	if (diffDay < DAYS_PER_MONTH) return `${diffDay}d`;
	if (style === RelativeTimeStyle.Date) return new Date(timestamp).toLocaleDateString();

	const diffYear = Math.floor(diffDay / DAYS_PER_YEAR);
	if (diffYear > 0) return `${diffYear}y`;
	return `${Math.floor(diffDay / DAYS_PER_MONTH)}mo`;
}

/**
 * Guess an image MIME type from the leading bytes of a base64 payload.
 *
 * Four base64 characters encode exactly three bytes, so a prefix comparison
 * reads the magic number without decoding anything. Data URLs previously
 * hardcoded `image/png` for every format.
 *
 * Anything unrecognised falls back to `image/*`: browsers sniff `<img>` sources
 * anyway, and an image-family type is a safer guess than
 * `application/octet-stream` for a payload we already know came from an image
 * entry. The `onerror` fallback in EntryRow covers whatever still fails.
 */
export function imageMimeFromBase64(base64: string): string {
	if (base64.startsWith('iVBORw0KGgo')) return 'image/png';
	if (base64.startsWith('/9j/')) return 'image/jpeg';
	if (base64.startsWith('R0lGOD')) return 'image/gif';
	if (base64.startsWith('UklGR')) return 'image/webp';
	// BMP magic is 42 4D. Base64 encodes three bytes per four characters, so
	// "Qk" alone only pins the first byte plus the high nibble of the second —
	// it would also match 42 40..42 4F. The third character disambiguates, and
	// all four of Qk0/Qk1/Qk2/Qk3 encode a genuine 42 4D (they differ only in
	// the third byte), so matching just one of them would miss 3 in 4 bitmaps.
	if (/^Qk[0-3]/.test(base64)) return 'image/bmp';
	return 'image/*';
}

/**
 * Format the two timestamps shown in Entry Preview.
 *
 * `updated_at` moves when a clip is starred too, not only when it is copied,
 * so it is labelled "Last changed" and omitted when it formats to the same
 * value as the first copy (which is the common case for new clips).
 */
export interface PreviewTimestamps {
	first: string;
	lastChanged: string | null;
}

export function previewTimestamps(createdAt: string, updatedAt: string): PreviewTimestamps {
	const firstDate = new Date(createdAt);
	const lastDate = new Date(updatedAt);
	const first = Number.isNaN(firstDate.getTime()) ? 'Unknown date' : firstDate.toLocaleString();
	const last = Number.isNaN(lastDate.getTime()) ? 'Unknown date' : lastDate.toLocaleString();
	return { first, lastChanged: last === first ? null : last };
}
