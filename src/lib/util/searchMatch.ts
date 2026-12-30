/**
 * Build the visible text for a history row, including search-match segments.
 *
 * The list request carries up to 4,000 characters of each entry (`full_text`)
 * while the row preview is only 200 characters. When a filter term occurs
 * after the preview, show a short snippet from `full_text` around the first
 * occurrence so the row explains why it matched. Sensitive entries stay as
 * the masked preview: never reconstruct unmasked text or highlight a match
 * that is hidden by masking.
 */

export interface MatchSegment {
	text: string;
	match: boolean;
}

export interface RowPreview {
	segments: MatchSegment[];
	/** True when the text is a window cut out of `full_text` around a match. */
	isSnippet: boolean;
	/** True when a filter is active but its match is not visible in this text. */
	matchHidden: boolean;
}

// A one-line row at 400px shows roughly a dozen characters before its end,
// so start a snippet shortly before the match instead of 60 characters back.
const SNIPPET_CONTEXT_BEFORE = 10;
const SNIPPET_CONTEXT_AFTER = 90;
// A preview match starting later than this is likely clipped by the narrow
// window, so trim the preview to a snippet around it.
const PREVIEW_VISIBLE_START_CHARS = 12;

function plain(text: string): RowPreview {
	return {
		segments: [{ text, match: false }],
		isSnippet: false,
		matchHidden: false
	};
}

function escapeRegex(text: string): string {
	return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

interface FoundMatch {
	index: number;
	length: number;
}

function findInsensitive(haystack: string, needle: string, from = 0): FoundMatch | null {
	const match = new RegExp(escapeRegex(needle), 'iu').exec(haystack.slice(from));
	return match ? { index: from + match.index, length: match[0].length } : null;
}

function splitMatches(text: string, query: string): MatchSegment[] {
	const segments: MatchSegment[] = [];
	let cursor = 0;
	const pattern = new RegExp(escapeRegex(query), 'giu');

	for (const found of text.matchAll(pattern)) {
		const index = found.index ?? 0;
		if (index > cursor) {
			segments.push({ text: text.slice(cursor, index), match: false });
		}
		segments.push({ text: found[0], match: true });
		cursor = index + found[0].length;
	}

	if (cursor < text.length) {
		segments.push({ text: text.slice(cursor), match: false });
	}

	return segments.length > 0 ? segments : [{ text, match: false }];
}

/** Keep a surrogate pair from being cut in half when sizing a snippet. */
function clampToCodePoint(text: string, index: number): number {
	if (index <= 0) return 0;
	if (index >= text.length) return text.length;
	const code = text.charCodeAt(index);
	if (code >= 0xdc00 && code <= 0xdfff) return index - 1;
	return index;
}

function snippetAround(
	fullText: string,
	matchIndex: number,
	matchLength: number,
	query: string
): RowPreview {
	let rawStart = clampToCodePoint(
		fullText,
		Math.max(0, matchIndex - SNIPPET_CONTEXT_BEFORE)
	);
	if (rawStart > 0) {
		const space = fullText.slice(rawStart, matchIndex).search(/\s/);
		if (space >= 0) rawStart += space + 1;
	}

	const matchEnd = matchIndex + matchLength;
	let rawEnd = matchEnd + SNIPPET_CONTEXT_AFTER;
	if (rawEnd < fullText.length) {
		const tail = fullText.slice(matchEnd, rawEnd);
		let lastSpace = -1;
		for (let i = tail.length - 1; i >= 0; i--) {
			if (/\s/.test(tail[i])) {
				lastSpace = i;
				break;
			}
		}
		if (lastSpace >= 0) rawEnd = matchEnd + lastSpace;
		else {
			const lastCode = fullText.charCodeAt(rawEnd - 1);
			if (lastCode >= 0xd800 && lastCode <= 0xdbff) rawEnd += 1;
		}
	}
	rawEnd = Math.min(fullText.length, rawEnd);

	const snippet = fullText.slice(rawStart, rawEnd).replace(/\s+/g, ' ').trim();
	const segments = splitMatches(snippet, query);
	if (rawStart > 0) segments.unshift({ text: '…', match: false });
	if (rawEnd < fullText.length) segments.push({ text: '…', match: false });

	return {
		segments,
		isSnippet: true,
		matchHidden: false
	};
}

export function buildRowPreview(
	preview: string,
	fullText: string | null,
	query: string,
	sensitive = false
): RowPreview {
	if (!query || sensitive) return plain(preview);

	const previewMatch = findInsensitive(preview, query);
	if (previewMatch) {
		if (previewMatch.index > PREVIEW_VISIBLE_START_CHARS) {
			return snippetAround(preview, previewMatch.index, previewMatch.length, query);
		}
		return {
			segments: splitMatches(preview, query),
			isSnippet: false,
			matchHidden: false
		};
	}

	if (fullText) {
		const found = findInsensitive(fullText, query);
		if (found) {
			return snippetAround(fullText, found.index, found.length, query);
		}
	}

	return {
		segments: [{ text: preview, match: false }],
		isSnippet: false,
		matchHidden: true
	};
}
