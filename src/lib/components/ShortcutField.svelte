<script lang="ts">
	import {
		formatAccelerator,
		onKeyLettersChanged,
		recordKey,
		rememberKeyLetter,
		unusableKeySentence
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
	/** Why the last key pressed while recording cannot be used. */
	let refused = $state('');
	/** Keys that are still down after they started or finished a recording. */
	const held = new Set<string>();
	/** The key whose press is about to click this button and start a recording. */
	let clickingKey: string | null = null;

	// What a key typed is kept outside Svelte; this counts the changes so that
	// every row shows them, not only the one that was recorded.
	let lettersVersion = $state(0);
	$effect(() => onKeyLettersChanged(() => (lettersVersion += 1)));
	let shown = $derived.by(() => {
		void lettersVersion;
		return formatAccelerator(value, $platform);
	});
	let labelId = $derived(`${id}-label`);
	let problemId = $derived(`${id}-problem`);
	let describedBy = $derived(problem ? `${problemId} ${hintId}` : hintId);
	// Listening is selected, like a row that is about to be pasted.
	let keyClass = $derived(
		['shortcut-key', recording && 'recording', value === '' && 'off']
			.filter(Boolean)
			.join(' ')
	);
	/** What the button says while it listens. */
	let listening = $state('');

	function start() {
		recording = true;
		refused = '';
		listening = 'Press keys…';
		if (clickingKey !== null) {
			held.add(clickingKey);
			clickingKey = null;
		}
	}

	function stop() {
		recording = false;
		refused = '';
		listening = '';
	}

	function keydown(e: KeyboardEvent) {
		// A key that started or finished a recording is still down. Its repeats
		// belong to nobody: they must not be recorded, nor click the button.
		if (e.repeat && held.has(e.code)) {
			e.preventDefault();
			e.stopPropagation();
			return;
		}
		if (!recording) {
			if (e.key === 'Enter' && !e.repeat) clickingKey = e.code;
			return;
		}
		// Tab or Shift+Tab alone can never be a shortcut here, so it leaves the
		// recording and moves the focus as it does everywhere else.
		if (e.key === 'Tab' && !e.ctrlKey && !e.metaKey && !e.altKey) {
			stop();
			return;
		}
		// While recording every key belongs to the shortcut: Escape cancels
		// instead of closing the dialog, and nothing is typed into a field.
		e.preventDefault();
		e.stopPropagation();
		held.add(e.code);
		if (e.key === 'Escape') {
			stop();
			return;
		}

		const result = recordKey(e, $platform);
		if (result.state === 'waiting') {
			refused = '';
			listening = result.pressed ? `${result.pressed}…` : 'Press keys…';
			return;
		}
		if (result.state === 'unusable') {
			refused = unusableKeySentence(result.reason);
			listening = 'Cannot use this key…';
			return;
		}
		rememberKeyLetter(e, $platform);
		stop();
		onrecord(result.accelerator);
	}

	function keyup(e: KeyboardEvent) {
		// Space would click the button when it is released after it finished a recording.
		if (held.delete(e.code)) e.preventDefault();
	}

	function blur() {
		stop();
		held.clear();
	}

	function clear() {
		stop();
		onrecord('');
	}
</script>

<div class="shortcut-field">
	<label for={id} id={labelId}>{label}</label>
	<div class="shortcut-keys">
		<!--
			A label names the button and hides what it says from a screen reader;
			naming it by the label and by itself reads the action and the keys.
		-->
		<button
			type="button"
			{id}
			class={keyClass}
			aria-labelledby="{labelId} {id}"
			aria-describedby={describedBy}
			title="Click, then press the keys"
			onclick={start}
			onkeydown={keydown}
			onkeyup={keyup}
			onblur={blur}
		>
			{recording ? listening : shown || 'None'}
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
	{:else if refused}
		<div class="field-error" role="alert">{refused}</div>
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
