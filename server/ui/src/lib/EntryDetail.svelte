<script lang="ts">
	import { MovableDialog, Button } from '@lkmc/system7-ui';
	import { copyText } from './clipboard';
	import { canDownloadEntry, hasMaskedSensitiveText } from './download';
	import { createEntryImage } from './entryImage.svelte';
	import { htmlToPlainText, rtfToPlainText } from './text';
	import type { EntryResponse } from './types';

	const TEXT_PREVIEW_LIMIT = 50_000;

	let {
		entry,
		onclose,
		ondownload
	}: {
		entry: EntryResponse;
		onclose: () => void;
		ondownload: (entry: EntryResponse) => void;
	} = $props();

	const image = createEntryImage(() =>
		entry.content_type === 'image' ? (entry.blob_url ?? null) : null
	);

	let activeView = $state('plain');
	let showAllText = $state(false);
	let copyState = $state<'idle' | 'copied' | 'error'>('idle');
	let copyMessage = $state('');

	$effect(() => {
		entry.id;
		activeView = 'plain';
		showAllText = false;
		copyState = 'idle';
		copyMessage = '';
	});

	let downloadable = $derived(canDownloadEntry(entry));
	let masked = $derived(hasMaskedSensitiveText(entry));

	let html = $derived(
		entry.flavors?.text_html ?? (entry.content_type === 'html' ? entry.text_content : null)
	);
	let rtf = $derived(
		entry.flavors?.text_rtf ?? (entry.content_type === 'rtf' ? entry.text_content : null)
	);
	let plain = $derived(
		entry.flavors?.text_plain ??
			(entry.content_type === 'text' ? entry.text_content : null) ??
			(html ? htmlToPlainText(html) : rtf ? rtfToPlainText(rtf) : entry.text_content ?? '')
	);
	let fileList = $derived(
		entry.flavors?.file_list ??
			(entry.content_type === 'file' && entry.text_content
				? entry.text_content.split('\n').filter((line) => line.trim().length > 0)
				: [])
	);

	let views = $derived.by(() => {
		const list: { id: string; label: string; text: string }[] = [];
		if (plain) list.push({ id: 'plain', label: html || rtf ? 'Plain' : 'Text', text: plain });
		if (html && !entry.sensitive) list.push({ id: 'html', label: 'HTML', text: html });
		if (rtf && !entry.sensitive) list.push({ id: 'rtf', label: 'RTF', text: rtf });
		return list;
	});
	let selectedView = $derived(views.find((view) => view.id === activeView) ?? views[0] ?? null);
	let viewText = $derived(selectedView?.text ?? '');
	let truncated = $derived(viewText.length > TEXT_PREVIEW_LIMIT && !showAllText);
	let shownText = $derived(truncated ? viewText.slice(0, TEXT_PREVIEW_LIMIT) : viewText);

	let copyableText = $derived.by(() => {
		if (entry.sensitive || entry.content_type === 'image') return null;
		if (entry.content_type === 'file') {
			if (fileList.length) return fileList.join('\n');
			return entry.text_content || null;
		}
		return viewText || null;
	});
	let canCopy = $derived(Boolean(copyableText));

	function formatDate(iso: string | null): string {
		if (!iso) return '--';
		const d = new Date(iso);
		const pad = (n: number) => String(n).padStart(2, '0');
		return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
	}

	function formatSize(bytes: number | null): string {
		if (bytes == null) return '';
		if (bytes < 1024) return bytes + ' B';
		if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + ' KB';
		return (bytes / (1024 * 1024)).toFixed(1) + ' MB';
	}

	function selectView(id: string) {
		activeView = id;
		showAllText = false;
		copyState = 'idle';
		copyMessage = '';
	}

	async function handleCopy() {
		if (!copyableText) return;
		copyMessage = '';
		try {
			await copyText(copyableText);
			copyState = 'copied';
			copyMessage = 'Copied to clipboard.';
		} catch (e: any) {
			copyState = 'error';
			copyMessage = e?.message || 'Could not copy to the clipboard.';
		}
	}
</script>

<MovableDialog title="Entry: {entry.id.substring(0, 12)}..." {onclose} width="min(600px, calc(100vw - 16px))">
	<div class="s7-root detail-root">
		<div class="detail-content">
			<div class="meta">
				<span>Type: <strong>{entry.content_type}</strong></span>
				<span>Starred: {entry.starred ? 'Yes' : 'No'}</span>
				{#if entry.blob_size != null}
					<span>Size: {formatSize(entry.blob_size)}</span>
				{/if}
				<span>Created: {formatDate(entry.created_at)}</span>
				<span>Last changed: {formatDate(entry.updated_at)}</span>
			</div>

			{#if entry.source_app}
				<div class="meta">
					<span>Source: {entry.source_app}</span>
				</div>
			{/if}

			{#if entry.sensitive}
				<div class="meta">
					<span class="sensitive-label">Sensitive: Yes</span>
					{#if masked}
						<span>Text is masked on this server; Download and Copy are unavailable.</span>
					{/if}
				</div>
			{/if}

			{#if entry.content_type === 'image' && image.objectUrl}
				<img class="img-full" src={image.objectUrl} alt="Clipboard content preview" />
			{:else if entry.content_type === 'image' && image.failed}
				<div class="empty-state">Image unavailable (authentication failed or blob missing).</div>
			{:else if entry.content_type === 'image'}
				<div class="empty-state">Loading image...</div>
			{:else if entry.content_type === 'file'}
				{#if fileList.length}
					<ul class="file-list">
						{#each fileList as file}
							<li>{file}</li>
						{/each}
					</ul>
				{:else}
					<div class="empty-state">No file names recorded.</div>
				{/if}
			{:else if viewText}
				{#if views.length > 1}
					<div class="view-tabs" role="group" aria-label="Text format">
						{#each views as view (view.id)}
							<button
								type="button"
								class="view-tab"
								aria-pressed={selectedView?.id === view.id}
								onclick={() => selectView(view.id)}
							>
								{view.label}
							</button>
						{/each}
					</div>
				{/if}
				<pre class={entry.sensitive ? 'text-content sensitive-content' : 'text-content'}>{shownText}</pre>
				{#if viewText.length > TEXT_PREVIEW_LIMIT}
					<div class="truncation-row">
						<span>
							Showing {shownText.length.toLocaleString()} of {viewText.length.toLocaleString()} characters.
						</span>
						<Button onclick={() => (showAllText = !showAllText)}>
							{showAllText ? 'Show less' : 'Show all'}
						</Button>
					</div>
				{/if}
			{:else}
				<div class="empty-state">No displayable content</div>
			{/if}

			{#if copyMessage}
				<div class={copyState === 'error' ? 'copy-status error' : 'copy-status'} role={copyState === 'error' ? 'alert' : 'status'}>
					{copyMessage}
				</div>
			{/if}

			<div class="actions">
				<Button onclick={handleCopy} disabled={!canCopy} title="Copy to clipboard">Copy</Button>
				<Button onclick={() => ondownload(entry)} disabled={!downloadable}>Download</Button>
				<Button onclick={onclose}>Close</Button>
			</div>
		</div>
	</div>
</MovableDialog>

<style>
	.detail-root {
		min-width: 0;
	}

	.detail-content {
		display: flex;
		flex-direction: column;
		gap: 8px;
		max-height: min(760px, calc(100dvh - 100px));
		overflow-y: auto;
		overflow-x: hidden;
		padding-right: 2px;
	}

	.meta {
		font-size: 12px;
		line-height: 1.4;
		color: #444;
	}

	.meta span {
		display: inline-block;
		margin-right: 12px;
	}

	.meta strong {
		color: #000;
	}

	.img-full {
		max-width: 100%;
		max-height: min(56dvh, 620px);
		object-fit: contain;
		border: 1px solid #ccc;
	}

	.view-tabs {
		display: flex;
		gap: 4px;
		flex-wrap: wrap;
		border-bottom: 1px solid #000;
		padding-bottom: 4px;
	}

	.view-tab {
		border: 1px solid #000;
		background: #fff;
		color: #000;
		padding: 5px 12px;
		font-family: inherit;
		font-size: 18px;
		line-height: 1.2;
		cursor: pointer;
	}

	.view-tab[aria-pressed='true'] {
		background: #000;
		color: #fff;
	}

	.view-tab:focus-visible {
		outline: 1px dotted #000;
		outline-offset: 2px;
	}

	@media (max-width: 720px) {
		.view-tab {
			min-height: 40px;
			padding: 8px 12px;
		}
	}

	.text-content {
		font-family: 'Monaco', 'Courier New', monospace !important;
		font-size: 12px;
		line-height: 1.45;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		word-break: normal;
		background: #f5f5f5;
		border: 1px inset;
		padding: 8px;
		max-height: min(46dvh, 520px);
		overflow-y: auto;
		margin: 0;
	}

	.file-list {
		margin: 0;
		padding: 8px 8px 8px 24px;
		background: #f5f5f5;
		border: 1px inset;
		font-family: 'Monaco', 'Courier New', monospace !important;
		font-size: 12px;
		line-height: 1.5;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		word-break: normal;
		max-height: min(40dvh, 420px);
		overflow-y: auto;
	}

	.truncation-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		flex-wrap: wrap;
		font-size: 13px;
		line-height: 1.35;
		color: #333;
	}

	.copy-status {
		font-size: 14px;
		line-height: 1.35;
		padding: 6px 8px;
		border: 1px solid #000;
		background: #f4f4f4;
	}

	.copy-status.error {
		background: #000;
		color: #fff;
	}

	.empty-state {
		text-align: center;
		padding: 32px 12px;
		font-size: 14px;
		color: #555;
	}

	.sensitive-label {
		color: #b00000;
		font-weight: bold;
	}

	.sensitive-content {
		color: #555;
	}

	.actions {
		display: flex;
		gap: 8px;
		justify-content: flex-end;
		flex-wrap: wrap;
		padding-top: 8px;
		border-top: 1px solid #ccc;
	}
</style>
