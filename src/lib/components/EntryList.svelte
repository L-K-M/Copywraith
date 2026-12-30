<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { listen } from '@tauri-apps/api/event';
	import type { ClipboardEntry } from '#lib/types.ts';
	import { TauriService } from '#lib/tauri.ts';
	import { now } from '#lib/util/clock.ts';
	import { isPausedAt, NOT_PAUSED, type CapturePauseStatus } from '#lib/util/capturePause.ts';
	import {
		entries,
		isLoading,
		isLoadingMore,
		loadMoreEntries,
		selectedEntryId,
		selectEntry,
		loadError,
		filterText,
		starredOnly,
		loadEntries,
		clearFilter,
		showAllEntries
	} from '#lib/util/clipboardStore.ts';
	import { emptyListState, type ListActionKind } from '#lib/util/listState.ts';
	import { Button, DataTable } from '@lkmc/system7-ui';
	import EntryRow from './EntryRow.svelte';

	import { QUICK_PASTE_SLOTS } from '#lib/util/keyboard.ts';
	import { isMobile } from '#lib/util/platform.ts';

	let {
		onpreview,
		quickKeysVisible = false
	}: { onpreview?: (entry: ClipboardEntry) => void; quickKeysVisible?: boolean } = $props();

	/*
	 * These widths are the single source of truth: DataTable renders them as a
	 * colgroup, which wins over any width set on the cells themselves. EntryRow
	 * used to declare a second, contradictory set (star 24px, type 40px, time
	 * 36px, actions 20px) that had no effect but read as if it did.
	 *
	 * The actions column now holds two buttons (preview and delete), so it is
	 * wider than before.
	 */
	const desktopColumns = [
		{ key: 'star', label: '', width: '32px', className: 'col-star-header' },
		{ key: 'content', label: 'Content' },
		{ key: 'type', label: 'Type', width: '78px' },
		{ key: 'time', label: 'Time', width: '72px' },
		{ key: 'actions', label: '', width: '58px' }
	];

	/*
	 * A phone is about 360px wide, so the desktop widths left the copied text
	 * about 100px. Each fixed column here is sized to its content at the
	 * mobile type sizes (16px badge and time, two 32px buttons) plus a
	 * 40px star target; everything else goes to the content column.
	 */
	const mobileColumns = [
		{ key: 'star', label: '', width: '40px', className: 'col-star-header' },
		{ key: 'content', label: 'Content' },
		{ key: 'type', label: 'Type', width: '40px', align: 'center' as const },
		{ key: 'time', label: 'Time', width: '44px', align: 'right' as const },
		{ key: 'actions', label: '', width: '64px' }
	];

	let columns = $derived($isMobile ? mobileColumns : desktopColumns);
	let loadingPlaceholder = $derived($isLoading && (!$isMobile || $entries.length === 0));
	let captureStatus: CapturePauseStatus = $state(NOT_PAUSED);
	let capturePaused = $derived(isPausedAt(captureStatus, $now));
	let listState = $derived(
		emptyListState({
			loading: loadingPlaceholder,
			error: $loadError,
			count: $entries.length,
			filter: $filterText,
			starredOnly: $starredOnly,
			mobile: $isMobile,
			capturePaused
		})
	);
	let approximateSearch = $derived(
		$entries.some((entry) => entry.approximate_search === true)
	);

	const BOTTOM_LOAD_THRESHOLD_PX = 48;
	let entryListElement: HTMLDivElement | null = null;
	let scrollElement: HTMLElement | null = null;

	onMount(() => {
		let observer: MutationObserver | undefined;
		let disposed = false;
		let unlistenPause: (() => void) | undefined;

		void tick().then(attachScrollListener);

		if (entryListElement) {
			observer = new MutationObserver(attachScrollListener);
			observer.observe(entryListElement, { childList: true, subtree: true });
		}

		TauriService.getCapturePause()
			.then((current) => {
				if (!disposed) captureStatus = current;
			})
			.catch((e) => console.error('Failed to read capture pause:', e));

		void listen<CapturePauseStatus>('capture-pause-changed', (event) => {
			if (!disposed) captureStatus = event.payload;
		})
			.then((stop) => {
				if (disposed) stop();
				else unlistenPause = stop;
			})
			.catch((e) => console.error('Failed to watch capture pause:', e));

		return () => {
			disposed = true;
			observer?.disconnect();
			unlistenPause?.();
			scrollElement?.removeEventListener('scroll', handleScroll);
		};
	});

	function runListAction(action: ListActionKind) {
		if (action === 'retry') {
			void loadEntries();
			return;
		}
		if (action === 'clear-filter') {
			clearFilter();
			return;
		}
		showAllEntries();
	}

	function attachScrollListener() {
		const nextScrollElement =
			entryListElement?.querySelector<HTMLElement>('.entry-list-scroll-body') ?? null;

		if (nextScrollElement === scrollElement) {
			return;
		}

		scrollElement?.removeEventListener('scroll', handleScroll);
		scrollElement = nextScrollElement;
		scrollElement?.addEventListener('scroll', handleScroll, { passive: true });
	}

	function handleScroll(e: Event) {
		const target = e.target;
		if (!(target instanceof HTMLElement)) {
			return;
		}

		const distanceFromBottom = target.scrollHeight - target.scrollTop - target.clientHeight;
		if (distanceFromBottom <= BOTTOM_LOAD_THRESHOLD_PX) {
			void loadMoreEntries();
		}
	}
</script>

<div class="entry-list" class:mobile={$isMobile} bind:this={entryListElement}>
	<!--
		On mobile the placeholder only covers the first load: the list reloads
		on every resume and sync, and swapping the rows for "Loading..." each
		time flashed the list and threw the user back to the top. The desktop
		popup keeps it for every load, so stale rows are never clickable while
		a new filter is loading.
	-->
	<DataTable
		{columns}
		bodyClass="entry-list-scroll-body"
		loading={loadingPlaceholder}
		loadingText="Loading clipboard..."
	>
		{#if $entries.length > 0}
			{#if approximateSearch}
				<tr class="search-notice-row">
					<td colspan={columns.length}>No exact match. Showing similar clips.</td>
				</tr>
			{/if}
			{#each $entries as entry, index (entry.id)}
				<EntryRow
					{entry}
					isFirst={index === 0}
					selected={$selectedEntryId === entry.id}
					quickKey={quickKeysVisible && index < QUICK_PASTE_SLOTS ? index + 1 : null}
					onselect={selectEntry}
					{onpreview}
				/>
			{/each}
		{:else if listState}
			<tr class="empty-state-row">
				<td colspan={columns.length} class="empty-state-cell">
					<div
						class="empty-state"
						role={listState.kind === 'error' ? 'alert' : undefined}
					>
						<div class="empty-title">{listState.title}</div>
						{#if listState.body}
							<div class="empty-body">{listState.body}</div>
						{/if}
						{#if listState.actions.length > 0}
							<div class="empty-actions">
								{#each listState.actions as action (action.action)}
									<Button onclick={() => runListAction(action.action)}>{action.label}</Button>
								{/each}
							</div>
						{/if}
					</div>
				</td>
			</tr>
		{/if}

		{#if $isLoadingMore}
			<tr class="load-more-row">
				<td colspan={columns.length}>Loading more...</td>
			</tr>
		{/if}
	</DataTable>
</div>

<style>
	.entry-list {
		flex: 1;
		overflow: hidden;
		display: flex;
		flex-direction: column;
	}

	.entry-list :global(th.col-star-header) {
		font-size: 12px;
		text-align: center;
	}

	.entry-list :global(.entry-list-scroll-body) {
		scrollbar-gutter: stable;
	}

	/*
	 * Mobile header labels use Geneva's 1x size, like a Finder list header.
	 * The library's cell rule is (0,3,2), so these selectors need four classes.
	 */
	.entry-list.mobile :global(.s7-data-table-header-container th) {
		padding: 4px 4px;
	}

	.entry-list.mobile :global(.s7-data-table-header-text) {
		font-size: 16px;
	}

	/*
	 * Touch scrolling does not need a 16px grab bar, and it cost 4% of the
	 * width. A thin System 7 thumb still shows where the list is.
	 */
	.entry-list.mobile :global(.entry-list-scroll-body::-webkit-scrollbar) {
		width: 6px;
	}

	.entry-list.mobile :global(.entry-list-scroll-body::-webkit-scrollbar-track) {
		background: var(--system7-color-paper, #fff);
		border-left: 1px solid var(--system7-color-ink, #000);
	}

	.entry-list.mobile :global(.entry-list-scroll-body::-webkit-scrollbar-thumb) {
		background: var(--system7-color-scrollbar-thumb, #ccccff);
		background-image: none;
		border: 1px solid var(--system7-color-ink, #000);
		box-shadow: none;
	}

	.entry-list.mobile :global(.load-more-row td) {
		font-size: 16px;
	}

	.entry-list :global(.load-more-row td) {
		padding: 8px;
		text-align: center;
		font-size: 12px;
		font-style: italic;
		color: #666;
	}

	.entry-list :global(.empty-state-cell) {
		padding: 0 !important;
		white-space: normal !important;
		overflow: visible !important;
		text-overflow: clip !important;
		border-bottom: none;
	}

	.empty-state {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 8px;
		padding: 28px 18px;
		text-align: center;
	}

	.empty-title {
		font-size: 13px;
		font-weight: bold;
		line-height: 1.3;
		max-width: 100%;
		overflow-wrap: anywhere;
	}

	.empty-body {
		font-size: 11px;
		line-height: 1.4;
		color: #444;
		max-width: 340px;
	}

	.empty-actions {
		display: flex;
		flex-wrap: wrap;
		justify-content: center;
		gap: 8px;
		margin-top: 4px;
	}

	.entry-list.mobile .empty-title {
		font-size: 16px;
	}

	.entry-list.mobile .empty-body {
		font-size: 16px;
		line-height: 20px;
	}

	.entry-list.mobile .empty-actions :global(.sys7-btn) {
		min-height: 44px;
	}

	.entry-list :global(.search-notice-row td) {
		padding: 4px 8px;
		text-align: center;
		font-size: 11px;
		font-style: italic;
		color: #333;
		border-bottom: 1px solid #000;
	}

	.entry-list.mobile :global(.search-notice-row td) {
		font-size: 16px;
		line-height: 20px;
	}
</style>
