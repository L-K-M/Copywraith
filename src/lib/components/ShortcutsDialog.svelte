<script lang="ts">
	import { Button, MovableDialog } from '@lkmc/system7-ui';
	import { isMobile, platform } from '#lib/util/platform.ts';

	let { onclose }: { onclose: () => void } = $props();

	let mod = $derived($platform === 'macos' ? '⌘' : 'Ctrl+');
	let shift = $derived($platform === 'macos' ? '⇧' : 'Shift+');
	let alt = $derived($platform === 'macos' ? '⌥' : 'Alt+');
	let rows = $derived([
		{ keys: `${mod}1 … ${mod}9`, action: 'Paste row 1 to 9' },
		{ keys: 'Enter', action: 'Paste the selected clip' },
		{ keys: `${shift}Enter / ${alt}Enter`, action: 'Paste as plain text' },
		{ keys: '↑ ↓ Home End', action: 'Move by one row or to the ends' },
		{ keys: 'Page Up / Page Down', action: 'Move ten rows' },
		{ keys: `Type / ${mod}F`, action: 'Filter, or focus the filter field' },
		{ keys: 'Escape', action: 'Clear the filter, or close the popup' },
		{ keys: `${mod}S`, action: 'Star or unstar the selected clip' },
		{ keys: `${mod}Y / Space`, action: 'Preview the selected or focused clip' },
		{ keys: `${mod}Backspace`, action: 'Delete selected clip (with an empty filter)' },
		{ keys: `${mod},`, action: 'Open settings' },
		{ keys: '?', action: 'Show this shortcut list' }
	]);
</script>

<MovableDialog title="Keyboard Shortcuts" {onclose} width={$isMobile ? '560px' : '430px'}>
	<div class="shortcuts" class:mobile={$isMobile}>
		<p class="intro">
			Type anywhere in the list to filter. Escape clears the filter before closing the popup.
		</p>
		<dl class="shortcut-list">
			{#each rows as row (row.action)}
				<dt><kbd>{row.keys}</kbd></dt>
				<dd>{row.action}</dd>
			{/each}
		</dl>
		<div class="actions">
			<Button onclick={onclose}>Close</Button>
		</div>
	</div>
</MovableDialog>

<style>
	.shortcuts {
		padding: 8px;
	}

	.intro {
		margin: 0 0 8px;
		font-size: 11px;
		line-height: 1.35;
		color: #444;
	}

	.shortcut-list {
		display: grid;
		grid-template-columns: max-content minmax(0, 1fr);
		gap: 4px 12px;
		align-items: baseline;
		margin: 0;
		font-size: 11px;
	}

	dt {
		text-align: right;
	}

	dd {
		margin: 0;
	}

	kbd {
		display: inline-block;
		padding: 1px 5px;
		border: 1px solid #000;
		border-radius: 3px;
		background: #fff;
		box-shadow: 1px 1px 0 #000;
		font-family: 'Geneva', 'Verdana', sans-serif;
		font-size: 10px;
		line-height: 1.25;
		white-space: nowrap;
	}

	.actions {
		display: flex;
		justify-content: flex-end;
		margin-top: 10px;
	}

	.shortcuts.mobile .intro,
	.shortcuts.mobile .shortcut-list,
	.shortcuts.mobile kbd {
		font-size: 16px;
	}

	.shortcuts.mobile .intro {
		line-height: 20px;
	}

	.shortcuts.mobile .shortcut-list {
		gap: 8px 12px;
	}

	.shortcuts.mobile kbd {
		white-space: normal;
	}

	.shortcuts.mobile .actions :global(.sys7-btn) {
		min-height: 44px;
	}
</style>
