/**
 * Choose the empty-state message for the history list.
 *
 * Null means there are rows to show. `loading` only wins when there is nothing
 * to show yet; a reload keeps touched rows visible on touch screens and the
 * list handles its own desktop placeholder.
 */
export type ListState =
	| 'loading'
	| 'error'
	| 'empty'
	| 'no-matches'
	| 'no-starred'
	| 'no-starred-matches';

export interface ListStateInput {
	loading: boolean;
	error: boolean;
	count: number;
	filter: string;
	starredOnly: boolean;
}

export function emptyListState({
	loading,
	error,
	count,
	filter,
	starredOnly
}: ListStateInput): ListState | null {
	if (count > 0) return null;
	if (loading) return 'loading';
	if (error) return 'error';

	const filtering = filter.length > 0;
	if (starredOnly && filtering) return 'no-starred-matches';
	if (starredOnly) return 'no-starred';
	if (filtering) return 'no-matches';
	return 'empty';
}
