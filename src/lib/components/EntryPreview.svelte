<script lang="ts">
	import { tick } from 'svelte';
	import type { ClipboardEntry } from '#lib/types.ts';
	import {
		pasteEntry,
		pasteEntryPlaintext,
		toggleStar,
		deleteEntry,
		setEntrySensitive
	} from '#lib/util/clipboardStore.ts';
	import { MovableDialog, Button } from '@lkmc/system7-ui';
	import { TauriService } from '#lib/tauri.ts';
	import { imageMimeFromBase64, previewTimestamps } from '#lib/util/clock.ts';
	import { isMobile } from '#lib/util/platform.ts';

	const REVEAL_TIMEOUT_MS = 15_000;

	let { entry, onclose }: { entry: ClipboardEntry; onclose: () => void } = $props();

	let imageData: string | null = $state(null);
	// Filled in only when the list projection had to truncate. Until then the
	// dialog renders the prefix the list already carries, so there is no blank
	// frame while the fetch is in flight.
	let fetchedText: string | null = $state(null);
	let isLoadingFullText = $state(false);
	let fullTextFailed = $state(false);
	let imageFailed = $state(false);

	let timestamps = $derived(previewTimestamps(entry.created_at, entry.updated_at));

	// Revealed payloads deliberately live only in this dialog instance. They are
	// not written to the entry store, and are discarded on close, blur, timeout,
	// or when the sensitivity answer changes.
	let revealedText: string | null = $state(null);
	let revealedImage: string | null = $state(null);
	let revealBusy = $state(false);
	let revealFailed = $state(false);
	let hasRevealed = $state(false);
	let sensitivityBusy = $state(false);
	let revealTimer: ReturnType<typeof setTimeout> | null = null;
	let revealRequest = 0;
	let contentColumn: HTMLDivElement | null = $state(null);

	let displayText = $derived(revealedText ?? fetchedText ?? entry.full_text);
	let visibleImageData = $derived(revealedImage ?? (entry.sensitive ? null : imageData));
	let imageSrc = $derived(
		visibleImageData ? `data:${imageMimeFromBase64(visibleImageData)};base64,${visibleImageData}` : null
	);
	let isRevealed = $derived(revealedText !== null || revealedImage !== null);

	function clearRevealTimer() {
		if (revealTimer !== null) {
			clearTimeout(revealTimer);
			revealTimer = null;
		}
	}

	function hideReveal() {
		revealRequest += 1;
		clearRevealTimer();
		revealedText = null;
		revealedImage = null;
		revealBusy = false;
		revealFailed = false;
	}

	$effect(() => {
		const id = entry.id;
		const hasImage = entry.has_image;
		const sensitive = entry.sensitive;
		const needsFullText = entry.full_text_truncated;
		let disposed = false;

		imageData = null;
		fetchedText = null;
		isLoadingFullText = false;
		fullTextFailed = false;
		imageFailed = false;
		hasRevealed = false;
		hideReveal();

		if (hasImage && !sensitive) {
			TauriService.getEntryImage(id)
				.then((data) => {
					if (disposed) return;
					imageData = data;
					// A null payload means the blob is gone, not that it is
					// still arriving — otherwise the dialog would sit on
					// "Loading image..." forever.
					imageFailed = data === null;
				})
				.catch((e) => {
					console.error('Failed to load entry image:', e);
					if (!disposed) imageFailed = true;
				});
		}

		if (needsFullText) {
			isLoadingFullText = true;
			TauriService.getEntryText(id)
				.then((text) => {
					// `!= null` rather than a truthiness check: an empty string is
					// a successful fetch, not a missing one.
					if (!disposed && text != null) fetchedText = text;
				})
				.catch((e) => {
					// The truncated prefix stays on screen, so this is not fatal
					// — but the user must be told that what they see is partial.
					console.error('Failed to load full entry text:', e);
					if (!disposed) fullTextFailed = true;
				})
				.finally(() => {
					if (!disposed) isLoadingFullText = false;
				});
		}

		return () => {
			disposed = true;
			clearRevealTimer();
		};
	});

	function handleImageDecodeError() {
		if (isRevealed) {
			hideReveal();
			revealFailed = true;
			return;
		}
		imageData = null;
		imageFailed = true;
	}

	function getTypeLabel(type: string): string {
		switch (type) {
			case 'text':
				return 'Plain Text';
			case 'html':
				return 'HTML';
			case 'rtf':
				return 'Rich Text';
			case 'image':
				return 'Image';
			case 'file':
				return 'File';
			default:
				return type;
		}
	}

	async function handleReveal() {
		if (isRevealed) {
			hideReveal();
			return;
		}
		if (revealBusy || !entry.sensitive) return;

		const id = entry.id;
		const wantsImage = entry.has_image;
		const request = ++revealRequest;
		revealBusy = true;
		revealFailed = false;

		try {
			const payload = wantsImage
				? await TauriService.revealEntryImage(id)
				: await TauriService.revealEntryText(id);
			if (request !== revealRequest) return;

			if (payload == null) {
				revealFailed = true;
				return;
			}
			if (wantsImage) {
				revealedImage = payload;
			} else {
				revealedText = payload;
			}
			hasRevealed = true;
			clearRevealTimer();
			revealTimer = setTimeout(hideReveal, REVEAL_TIMEOUT_MS);
		} catch {
			// Backend errors for this command are generic; never interpolate them
			// here because clipboard text must not reach logs or notifications.
			console.error('Sensitive entry reveal failed');
			if (request === revealRequest) revealFailed = true;
		} finally {
			if (request === revealRequest) revealBusy = false;
		}
	}

	async function handleSensitiveDecision() {
		if (sensitivityBusy) return;
		hideReveal();
		sensitivityBusy = true;
		try {
			await setEntrySensitive(entry.id, !entry.sensitive);
		} finally {
			sensitivityBusy = false;
		}
		// The button that was pressed is gone now. Without this the keyboard
		// would start over at the top of the window.
		await tick();
		contentColumn
			?.querySelector<HTMLButtonElement>('.sensitive-tools button, .sensitivity-secondary button')
			?.focus();
	}

	async function handlePaste() {
		await pasteEntry(entry.id);
		onclose();
	}

	async function handlePastePlaintext() {
		await pasteEntryPlaintext(entry.id);
		onclose();
	}

	function handleStar() {
		toggleStar(entry.id);
	}

	function handleDelete() {
		deleteEntry(entry.id);
		onclose();
	}
</script>

<svelte:window onblur={hideReveal} />

<!-- On a phone the width is capped by the viewport; the extra width only
	matters in landscape, where the preview switches to two columns. -->
<MovableDialog title="Entry Preview" onclose={onclose} width={$isMobile ? '720px' : '420px'}>
	<div class="preview-content" class:mobile={$isMobile}>
		<div class="meta">
			<div class="meta-row">
				<span class="meta-label">Type:</span>
				<span class="meta-value">{getTypeLabel(entry.content_type)}</span>
			</div>
			<div class="meta-row">
				<span class="meta-label">First copied:</span>
				<span class="meta-value">{timestamps.first}</span>
			</div>
			{#if timestamps.lastChanged}
				<div class="meta-row">
					<span class="meta-label">Last changed:</span>
					<span class="meta-value">{timestamps.lastChanged}</span>
				</div>
			{/if}
			{#if entry.source_app}
				<div class="meta-row">
					<span class="meta-label">Source:</span>
					<span class="meta-value">{entry.source_app}</span>
				</div>
			{/if}
			<div class="meta-row">
				<span class="meta-label">Starred:</span>
				<span class="meta-value">{entry.starred ? 'Yes' : 'No'}</span>
			</div>
			{#if entry.sensitive}
				<div class="meta-row">
					<span class="meta-label">Sensitive:</span>
					<span class="meta-value sensitive-label">Yes</span>
				</div>
			{/if}
		</div>

		<div class="content-column" class:sensitive={entry.sensitive} bind:this={contentColumn}>
			<div class="content-display">
				{#if entry.sensitive}
					<div class="sensitive-tools" role="group" aria-label="Sensitivity controls">
						<Button onclick={handleReveal} disabled={revealBusy}>
							{revealBusy ? 'Showing...' : isRevealed ? 'Hide' : 'Show'}
						</Button>
						<Button
							onclick={handleSensitiveDecision}
							disabled={sensitivityBusy || !hasRevealed}
							aria-describedby={!hasRevealed ? 'sensitive-decision-reason' : undefined}
						>
							{sensitivityBusy ? 'Saving...' : 'Not Sensitive on This Device'}
						</Button>
						{#if !hasRevealed}
							<span id="sensitive-decision-reason" class="sensitive-hint">Show before choosing Not Sensitive.</span>
						{/if}
					</div>
				{/if}
				{#if revealFailed}
					<div class="reveal-error" role="alert">This entry could not be shown. Nothing was revealed.</div>
				{/if}
				{#if entry.has_image && imageSrc}
					<div class="image-container">
						<img src={imageSrc} alt="Clipboard preview" onerror={handleImageDecodeError} />
					</div>
				{:else if entry.has_image && imageFailed && !entry.sensitive}
					<div class="empty-content failed" role="alert">
						This image could not be loaded. The stored file may be missing.
					</div>
				{:else if entry.has_image && !entry.sensitive}
					<div class="empty-content">Loading image...</div>
				{:else if displayText}
					<pre class="text-content" class:sensitive-content={entry.sensitive && !isRevealed}>{displayText}</pre>
					{#if isLoadingFullText}
						<div class="loading-more" role="status">Loading the rest of this entry...</div>
					{:else if fullTextFailed}
						<div class="loading-more failed" role="alert">
							Showing a shortened version — the rest of this entry could not be loaded.
						</div>
					{/if}
				{:else if entry.preview}
					<pre class="text-content" class:sensitive-content={entry.sensitive && !isRevealed}>{entry.preview}</pre>
				{:else}
					<div class="empty-content">No displayable content</div>
				{/if}
			</div>
			{#if !entry.sensitive}
				<div class="sensitivity-secondary">
					<Button onclick={handleSensitiveDecision} disabled={sensitivityBusy}>
						{sensitivityBusy ? 'Saving...' : 'Mark as Sensitive on This Device'}
					</Button>
				</div>
			{/if}
		</div>

		<div class="actions">
			<!-- Android cannot paste into another app; these only copy. -->
			<Button onclick={handlePaste}>{$isMobile ? 'Copy' : 'Paste'}</Button>
			<Button onclick={handlePastePlaintext}>{$isMobile ? 'Copy as Text' : 'Paste as Text'}</Button>
			<Button onclick={handleStar}>{entry.starred ? 'Unstar' : 'Star'}</Button>
			<Button onclick={handleDelete}>Delete</Button>
		</div>
	</div>
</MovableDialog>

<style>
	.preview-content {
		padding: 8px;
	}

	.meta-row {
		display: flex;
		gap: 8px;
		font-size: 11px;
		padding: 2px 0;
	}

	.meta-label {
		font-weight: bold;
		width: 78px;
		flex-shrink: 0;
	}

	.meta-value {
		color: #444;
	}

	/* The content and its buttons share this height, so the actions below stay
	   inside a 480px window. */
	.content-column {
		--image-max: min(192px, calc(100vh - 288px));
		display: flex;
		flex-direction: column;
		margin-top: 8px;
		max-height: min(240px, calc(100vh - 240px));
	}

	/* A sensitive entry has one more line of details above. */
	.content-column.sensitive {
		--image-max: min(178px, calc(100vh - 302px));
		max-height: min(222px, calc(100vh - 258px));
	}

	.content-display {
		border: 1px solid #000;
		border-right-color: #fff;
		border-bottom-color: #fff;
		background: #fff;
		min-height: 60px;
		overflow-y: auto;
	}

	.sensitive-tools {
		--system7-control-font-size: 12px;
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		padding: 4px;
		border-bottom: 1px solid #ddd;
		background: #f4f4f4;
	}

	.sensitive-tools :global(.sys7-btn) {
		min-height: 24px;
		padding: 2px 8px 1px;
		border-radius: 4px;
	}

	.sensitive-hint {
		align-self: center;
		color: #666;
		font-size: 10px;
	}

	.sensitivity-secondary {
		--system7-control-font-size: 12px;
		display: flex;
		justify-content: flex-end;
		margin-top: 4px;
	}

	.sensitivity-secondary :global(.sys7-btn) {
		min-height: 24px;
		padding: 2px 8px 1px;
		border-radius: 4px;
	}

	.reveal-error {
		padding: 4px 6px;
		border-bottom: 1px solid #ddd;
		color: #a01717;
		font-size: 10px;
	}

	.text-content {
		font-family: 'Monaco', 'Courier New', monospace;
		font-size: 11px;
		padding: 6px;
		margin: 0;
		white-space: pre-wrap;
		word-break: break-all;
	}

	.image-container {
		padding: 4px;
		display: flex;
		align-items: center;
		justify-content: center;
	}

	.image-container img {
		max-width: 100%;
		max-height: var(--image-max);
		image-rendering: auto;
	}

	.empty-content {
		padding: 16px;
		text-align: center;
		color: #888;
		font-size: 11px;
	}

	.loading-more {
		padding: 4px 6px;
		border-top: 1px solid #ddd;
		color: #888;
		font-size: 10px;
		font-style: italic;
	}

	.loading-more.failed {
		color: #a01717;
		font-style: normal;
	}

	.empty-content.failed {
		color: #a01717;
	}

	.sensitive-content {
		font-style: italic;
	}

	.sensitive-label {
		color: #c44;
		font-weight: bold;
	}

	.actions {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 8px;
		margin-top: 10px;
	}

	.actions :global(.sys7-btn) {
		box-sizing: border-box;
		width: 100%;
		padding: 4px 8px 3px;
		white-space: nowrap;
	}

	/* Short desktop windows still need both action rows on screen. */
	@media (max-height: 340px) {
		.preview-content:not(.mobile) {
			padding: 4px 8px;
		}

		.preview-content:not(.mobile) .meta-row {
			padding: 0;
		}

		.preview-content:not(.mobile) .content-column {
			--image-max: calc(100vh - 275px);
			margin-top: 4px;
			/* What is left beside the title, five lines of details and the actions. */
			max-height: calc(100vh - 232px);
		}

		.preview-content:not(.mobile) .content-display {
			min-height: 40px;
		}

		.preview-content:not(.mobile) .actions {
			gap: 6px;
			margin-top: 6px;
		}

		.preview-content:not(.mobile) .actions :global(.sys7-btn) {
			padding: 3px 6px 2px;
		}
	}

	/*
	 * Phone layout. The dialog sits inside .s7-root there, so every element
	 * without its own font-size would be Geneva 24px and the desktop 10-11px
	 * sizes are illegible in Geneva; 16px is the font's crisp 1x size.
	 *
	 * The text box is capped so the whole dialog fits the viewport: 93px is
	 * the backdrop margin plus the dialog frame, title bar and body padding,
	 * 3px covers the box border and rounding (96px in landscape), and portrait
	 * also reserves 236px for five meta rows and two button rows (332px).
	 * The flex column below still shrinks the box if that estimate is off.
	 */
	.preview-content.mobile {
		--preview-box-max: calc(
			100vh - env(safe-area-inset-top, 0px) - env(safe-area-inset-bottom, 0px) - 332px
		);
		display: flex;
		flex-direction: column;
		flex: 1 1 auto;
		min-height: 0;
		padding: 0;
	}

	@supports (height: 100dvh) {
		.preview-content.mobile {
			--preview-box-max: calc(
				100dvh - env(safe-area-inset-top, 0px) - env(safe-area-inset-bottom, 0px) - 332px
			);
		}
	}

	.mobile .sensitive-tools {
		--system7-control-font-size: 16px;
		gap: 8px;
		padding: 6px;
	}

	.mobile .sensitive-tools :global(.sys7-btn) {
		min-height: 44px;
		padding: 4px 10px 3px;
	}

	.mobile .sensitive-hint {
		font-size: 16px;
		line-height: 20px;
	}

	.mobile .sensitivity-secondary {
		--system7-control-font-size: 16px;
		margin-top: 6px;
	}

	.mobile .sensitivity-secondary :global(.sys7-btn) {
		min-height: 44px;
		padding: 4px 10px 3px;
	}

	.mobile .reveal-error {
		font-size: 16px;
		line-height: 20px;
		padding: 6px 8px;
	}

	.mobile .meta-row {
		line-height: 20px;
	}

	.mobile .meta-label,
	.mobile .meta-value {
		font-size: 16px;
	}

	.mobile .meta-label {
		width: 96px;
	}

	.mobile .meta-value {
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.mobile .content-column {
		--image-max: calc(var(--preview-box-max) - 68px);
		flex: 0 1 auto;
		min-height: 96px;
		max-height: var(--preview-box-max);
	}

	/* Monospace is kept on purpose: copied text is often code or commands,
	   where indentation and look-alike characters (0/O, l/1) matter. The
	   library forces Geneva with !important, so this has to as well. */
	.mobile .text-content {
		font-family: 'Monaco', 'Courier New', monospace !important;
		font-size: 16px;
		line-height: 1.35;
		padding: 8px;
		word-break: normal;
		overflow-wrap: anywhere;
	}

	.mobile .empty-content,
	.mobile .loading-more {
		font-size: 16px;
		line-height: 20px;
	}

	.mobile .loading-more {
		padding: 6px 8px;
	}

	/* 2x2 grid of equal buttons: four in a row do not fit a phone width. */
	.mobile .actions {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 8px;
		margin-top: 12px;
	}

	.mobile .actions :global(.sys7-btn) {
		width: 100%;
		min-height: 44px;
		padding: 4px 8px 3px;
		white-space: nowrap;
	}

	/* Landscape phones have width to spare but little height: details and
	   buttons go left, the text gets the full height on the right. */
	@media (orientation: landscape) and (min-width: 600px) {
		.preview-content.mobile {
			--preview-box-max: calc(
				100vh - env(safe-area-inset-top, 0px) - env(safe-area-inset-bottom, 0px) - 96px
			);
			display: grid;
			grid-template-columns: 288px minmax(0, 1fr);
			grid-template-rows: auto 1fr;
			grid-template-areas:
				'meta content'
				'actions content';
			column-gap: 16px;
		}

		@supports (height: 100dvh) {
			.preview-content.mobile {
				--preview-box-max: calc(
					100dvh - env(safe-area-inset-top, 0px) - env(safe-area-inset-bottom, 0px) - 96px
				);
			}
		}

		.mobile .meta {
			grid-area: meta;
		}

		/* Five meta rows plus two button rows must fit a 360px-tall screen. */
		.mobile .meta-row {
			padding: 0;
		}

		.mobile .content-column {
			grid-area: content;
			margin-top: 0;
			min-height: 0;
		}

		.mobile .content-display {
			min-height: 0;
		}

		.mobile .actions {
			grid-area: actions;
			align-self: end;
			margin-top: 8px;
		}
	}
</style>
