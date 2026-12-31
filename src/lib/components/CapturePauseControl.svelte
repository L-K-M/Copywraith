<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { listen } from '@tauri-apps/api/event';
	import { TauriService } from '#lib/tauri.ts';
	import { now } from '#lib/util/clock.ts';
	import { notify } from '#lib/util/notifications.ts';
	import {
		NOT_PAUSED,
		PAUSE_CHOICES,
		isPausedAt,
		pauseLabel,
		type CapturePauseStatus
	} from '#lib/util/capturePause.ts';

	let status: CapturePauseStatus = $state(NOT_PAUSED);
	let menuOpen = $state(false);
	let pauseButtonElement: HTMLButtonElement | undefined = $state();
	let menuElement: HTMLDivElement | undefined = $state();
	// The shared clock ticks slowly; use the current time too so a new pause
	// does not round up to an extra minute until the next tick.
	let paused = $derived(isPausedAt(status, Math.max($now, Date.now())));
	let label = $derived(pauseLabel(status, Math.max($now, Date.now())));

	onMount(() => {
		let unlisten: (() => void) | undefined;
		let unlistenPopupShow: (() => void) | undefined;
		let disposed = false;

		TauriService.getCapturePause()
			.then((current) => {
				if (!disposed) status = current;
			})
			.catch((e) => console.error('Failed to read the capture pause:', e));

		void listen<CapturePauseStatus>('capture-pause-changed', (event) => {
			status = event.payload;
		})
			.then((stop) => {
				if (disposed) stop();
				else unlisten = stop;
			})
			.catch((e) => console.error('Failed to watch the capture pause:', e));

		void listen('popup-show', () => {
			// A hidden popup keeps its component mounted; a menu left open must
			// not still be waiting on the next activation.
			menuOpen = false;
		})
			.then((stop) => {
				if (disposed) stop();
				else unlistenPopupShow = stop;
			})
			.catch((e) => console.error('Failed to watch popup activation:', e));

		return () => {
			disposed = true;
			unlisten?.();
			unlistenPopupShow?.();
		};
	});

	function menuItems(): HTMLButtonElement[] {
		return menuElement ? [...menuElement.querySelectorAll<HTMLButtonElement>('button')] : [];
	}

	async function focusMenuItem(index: number) {
		await tick();
		const items = menuItems();
		if (items.length === 0) return;
		const wrapped = ((index % items.length) + items.length) % items.length;
		items[wrapped]?.focus();
	}

	function closeMenu(restoreFocus = false) {
		if (!menuOpen) return;
		menuOpen = false;
		if (restoreFocus) pauseButtonElement?.focus();
	}

	function toggleMenu() {
		menuOpen = !menuOpen;
		if (menuOpen) void focusMenuItem(0);
	}

	async function choose(minutes: number | null | 'resume') {
		closeMenu(true);
		try {
			status =
				minutes === 'resume'
					? await TauriService.resumeCapture()
					: await TauriService.pauseCapture(minutes);
		} catch (e) {
			notify('error', `Could not change capture: ${e}`);
		}
	}

	function handleMenuKeydown(e: KeyboardEvent) {
		// Captured on the window, before the popup's handler, because WebKit does
		// not focus a clicked button and focus may be anywhere while the menu is
		// open. Menu keys must not reach the list shortcuts behind the menu.
		if (!menuOpen) return;

		const inMenu =
			menuElement !== undefined && e.target instanceof Node && menuElement.contains(e.target);

		if (e.key === 'Escape') {
			e.preventDefault();
			e.stopPropagation();
			closeMenu(true);
			return;
		}

		if (!inMenu) {
			if (e.key === 'Tab') {
				closeMenu(false);
				return;
			}
			e.preventDefault();
			e.stopPropagation();
			closeMenu(e.key === 'Enter' || e.key === ' ');
			return;
		}

		if (e.key === 'Tab') {
			closeMenu(false);
			return;
		}

		if (e.metaKey || e.ctrlKey || e.altKey) {
			e.preventDefault();
			e.stopPropagation();
			closeMenu(false);
			return;
		}

		if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End') {
			const items = menuItems();
			if (items.length === 0) return;
			e.preventDefault();
			e.stopPropagation();
			const current = items.indexOf(document.activeElement as HTMLButtonElement);
			const next =
				e.key === 'Home'
					? 0
					: e.key === 'End'
						? items.length - 1
						: e.key === 'ArrowDown'
							? (current + 1 + items.length) % items.length
							: (current - 1 + items.length) % items.length;
			items[next]?.focus();
		}
	}
</script>

<svelte:window
	onclick={() => {
		menuOpen = false;
	}}
	onkeydowncapture={handleMenuKeydown}
/>

<div class="capture-pause">
	<button
		bind:this={pauseButtonElement}
		type="button"
		class="pause-button"
		class:paused
		aria-haspopup="menu"
		aria-expanded={menuOpen}
		title={paused
			? 'Copywraith is not recording the clipboard. Click to resume or change.'
			: 'Temporarily stop recording the clipboard'}
		onclick={(e) => {
			e.stopPropagation();
			toggleMenu();
		}}
	>
		{paused ? label : 'Pause'}
	</button>

	{#if menuOpen}
		<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
		<div
			bind:this={menuElement}
			class="pause-menu"
			role="menu"
			tabindex="-1"
			onclick={(e) => e.stopPropagation()}
		>
			{#if paused}
				<button type="button" role="menuitem" onclick={() => choose('resume')}>
					Resume capture
				</button>
				<div class="separator" role="separator"></div>
			{/if}
			{#each PAUSE_CHOICES as choice (choice.label)}
				<button type="button" role="menuitem" onclick={() => choose(choice.minutes)}>
					{choice.label}
				</button>
			{/each}
		</div>
	{/if}
</div>

<style>
	.capture-pause {
		position: relative;
	}

	.pause-button {
		padding: 2px 6px;
		border: 1px solid #777;
		background: #f5f5f5;
		color: inherit;
		font: inherit;
		font-size: 13px;
		white-space: nowrap;
		cursor: pointer;
	}

	/* A sleeping ghost is hard to miss: full inversion, like a selected item. */
	.pause-button.paused {
		border-color: #000;
		background: #000;
		color: #fff;
	}

	.pause-menu {
		position: absolute;
		right: 0;
		bottom: calc(100% + 4px);
		z-index: 30;
		display: flex;
		flex-direction: column;
		min-width: 170px;
		padding: 2px 0;
		border: 1px solid #000;
		background: #fff;
		box-shadow: 2px 2px 0 #000;
	}

	.pause-menu button {
		padding: 3px 14px;
		border: none;
		background: none;
		color: inherit;
		font: inherit;
		font-size: 13px;
		text-align: left;
		white-space: nowrap;
		cursor: pointer;
	}

	.pause-menu button:hover,
	.pause-menu button:focus-visible {
		background: #000;
		color: #fff;
		outline: none;
	}

	.separator {
		margin: 2px 0;
		border-top: 1px dotted #000;
	}
</style>
