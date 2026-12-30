/**
 * Choose the empty-state view for the history list.
 *
 * Null means there are rows to show. `loading` only wins when there is nothing
 * to show yet; a reload keeps touched rows visible on touch screens and the
 * list handles its own desktop placeholder.
 */
export type ListStateKind =
	| 'loading'
	| 'error'
	| 'empty'
	| 'no-matches'
	| 'no-starred'
	| 'no-starred-matches';

export type ListActionKind = 'clear-filter' | 'show-all' | 'retry';

export interface ListAction {
	label: string;
	action: ListActionKind;
}

export interface ListStateView {
	kind: ListStateKind;
	title: string;
	body: string | null;
	actions: ListAction[];
}

export interface ListStateInput {
	loading: boolean;
	error: boolean;
	count: number;
	filter: string;
	starredOnly: boolean;
	mobile?: boolean;
	capturePaused?: boolean;
}

const EMPTY_TITLE = 'Nothing in your clipboard history yet.';
const EMPTY_DESKTOP_BODY = 'Copy some text, a link, or an image. It will show up here.';
const EMPTY_MOBILE_BODY =
	'Copywraith imports the current clipboard when you open or resume it. Other apps can also share clips to it.';
const EMPTY_PAUSED_BODY = 'Capture is paused. Resume capture to keep saving new clips.';

export function emptyListState({
	loading,
	error,
	count,
	filter,
	starredOnly,
	mobile = false,
	capturePaused = false
}: ListStateInput): ListStateView | null {
	if (count > 0) return null;
	if (loading) {
		return { kind: 'loading', title: 'Loading clipboard...', body: null, actions: [] };
	}
	if (error) {
		return {
			kind: 'error',
			title: 'Clipboard history could not be loaded.',
			body: null,
			actions: [{ label: 'Retry', action: 'retry' }]
		};
	}

	const filtering = filter.length > 0;
	if (starredOnly && filtering) {
		return {
			kind: 'no-starred-matches',
			title: `No starred clips match "${filter}"`,
			body: null,
			actions: [
				{ label: 'Clear filter', action: 'clear-filter' },
				{ label: 'Show all clips', action: 'show-all' }
			]
		};
	}
	if (starredOnly) {
		return {
			kind: 'no-starred',
			title: 'No starred clips yet.',
			body: 'Star a clip to keep it here.',
			actions: [{ label: 'Show all clips', action: 'show-all' }]
		};
	}
	if (filtering) {
		return {
			kind: 'no-matches',
			title: `No matches for "${filter}"`,
			body: null,
			actions: [{ label: 'Clear filter', action: 'clear-filter' }]
		};
	}

	const body = capturePaused
		? EMPTY_PAUSED_BODY
		: mobile
			? EMPTY_MOBILE_BODY
			: EMPTY_DESKTOP_BODY;
	return { kind: 'empty', title: EMPTY_TITLE, body, actions: [] };
}

export interface CountLabelInput {
	count: number;
	hasMore: boolean;
	filter: string;
	starredOnly: boolean;
	error: boolean;
}

/** Status-bar count: partial matches and pages carry a plus, errors say so. */
export function listCountLabel({
	count,
	hasMore,
	filter,
	starredOnly,
	error
}: CountLabelInput): string {
	if (error) return 'History unavailable';

	const plus = hasMore ? '+' : '';
	const plural = count === 1 && !hasMore;
	const suffix = starredOnly ? ' (starred)' : '';
	const unit = filter ? 'match' : 'item';
	const ending = plural ? '' : unit === 'match' ? 'es' : 's';
	return `${count}${plus} ${unit}${ending}${suffix}`;
}
