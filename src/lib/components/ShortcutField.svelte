<script lang="ts">
	import {
		acceleratorFromEvent,
		formatAccelerator,
		modifiersHeld
	} from '#lib/util/shortcut.ts';
	import { platform } from '#lib/util/platform.ts';

	interface Props {
		id: string;
		label: string;
		/** The stored accelerator. Empty turns the shortcut off. */
		value: string;
		/** A sentence under the keys, when something is wrong with them. */
		problem?: string | null;
		/** The id of the text that explains how to record. */
		hintId: string;
		/** Called with the keys that were recorded; empty turns the shortcut off. */
		onrecord: (accelerator: string) => void;
	}

	let { id, label, value, problem = null, hintId, onrecord }: Props = $props();

	let recording = $state(false);
	/** The modifier keys held so far, shown while waiting for the main key. */
	let pressed = $state('');

	let shown = $derived(formatAccelerator(value, $platform));
	let problemId = $derived(`${id}-problem`);
	let describedBy = $derived(problem ? `${problemId} ${hintId}` : hintId);
	// Listening is selected, like a row that is about to be pasted.
	let keyClass = $derived(
		['shortcut-key', recording && 'recording', value === '' && 'off']
			.filter(Boolean)
			.join(' ')
	);

	function start() {
		recording = true;
		pressed = '';
	}

	function stop() {
		recording = false;
		pressed = '';
	}

	function record(e: KeyboardEvent) {
		if (!recording || e.isComposing) return;
		// While recording, every key belongs to the shortcut: Tab does not move
		// the focus and Escape cancels instead of closing the dialog.
		e.preventDefault();
		e.stopPropagation();
		if (e.key === 'Escape') {
			stop();
			return;
		}

		pressed = modifiersHeld(e, $platform);
		const accelerator = acceleratorFromEvent(e, $platform);
		if (accelerator === null) return;
		stop();
		onrecord(accelerator);
	}

	function clear() {
		stop();
		onrecord('');
	}
</script>

<div class="shortcut-field">
	<label for={id}>{label}</label>
	<div class="shortcut-keys">
		<button
			type="button"
			{id}
			class={keyClass}
			aria-describedby={describedBy}
			title="Click, then press the keys"
			onclick={start}
			onkeydown={record}
			onblur={stop}
		>
			{#if recording}
				{pressed ? `${pressed}…` : 'Press keys…'}
			{:else}
				{shown || 'None'}
			{/if}
		</button>
		{#if value !== ''}
			<button
				type="button"
				class="shortcut-clear"
				aria-label="Turn off the {label} shortcut"
				title="Turn off"
				onclick={clear}
			>
				<svg viewBox="0 0 10 10" width="10" height="10" focusable="false" aria-hidden="true">
					<line x1="1" y1="1" x2="9" y2="9" stroke="currentColor" stroke-width="1.5" />
					<line x1="9" y1="1" x2="1" y2="9" stroke="currentColor" stroke-width="1.5" />
				</svg>
			</button>
		{/if}
	</div>
	{#if problem}
		<div class="field-error" id={problemId} role="alert">{problem}</div>
	{/if}
</div>

<style>
	/*
	 * Label and keys share a line, so the three rows take about half the room
	 * three text fields took. At the smallest window size that is the
	 * difference between scrolling to the notes under them and reading them.
	 */
	.shortcut-field {
		display: grid;
		grid-template-columns: 118px minmax(0, 1fr);
		column-gap: 8px;
		row-gap: 3px;
		align-items: center;
	}

	.shortcut-field label {
		font-size: 12px;
		font-weight: bold;
	}

	.shortcut-keys {
		display: flex;
		align-items: center;
		gap: 4px;
		min-width: 0;
	}

	/* A field that takes keys instead of text, with the library's input look. */
	.shortcut-key {
		flex: 1;
		min-width: 0;
		height: 22px;
		padding: 0 6px;
		border: 1px solid var(--system7-color-ink, #000);
		border-radius: 0;
		background: var(--system7-color-paper, #fff);
		color: var(--system7-color-ink, #000);
		font: inherit;
		font-size: 12px;
		text-align: left;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
		cursor: pointer;
	}

	.shortcut-key.off {
		color: var(--system7-color-disabled-ink, #808080);
	}

	/* Listening is selected, like a row that is about to be pasted. */
	.shortcut-key:active,
	.shortcut-key.recording {
		background: var(--system7-color-accent, #000);
		color: var(--system7-color-accent-text, #fff);
	}

	.shortcut-key:focus-visible,
	.shortcut-clear:focus-visible {
		outline: 1px dotted var(--system7-color-focus-ring, var(--system7-color-accent, #000));
		outline-offset: 1px;
	}

	/* The library's close-box clear control, as on its text inputs. */
	.shortcut-clear {
		flex: none;
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 14px;
		height: 14px;
		padding: 0;
		border: 1px solid var(--system7-color-ink, #000);
		background: var(--system7-color-paper, #fff);
		color: var(--system7-color-ink, #000);
		cursor: pointer;
	}

	.shortcut-clear:active {
		background: var(--system7-color-accent, #000);
		color: var(--system7-color-accent-text, #fff);
	}

	.shortcut-clear svg {
		display: block;
	}

	/* Spans both columns, so a long sentence wraps under the label too. */
	.field-error {
		grid-column: 1 / -1;
		margin-top: 1px;
		font-size: 10px;
		font-weight: bold;
		line-height: 1.35;
		color: #a01717;
	}
</style>
