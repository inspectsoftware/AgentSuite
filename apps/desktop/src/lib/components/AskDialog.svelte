<script lang="ts">
	import { suite, type Answer } from '../suite.svelte';
	import Dialog from './Dialog.svelte';

	let open = $state(false);
	let value = $state('');
	const ask = $derived(suite.ask);

	$effect(() => {
		if (ask) {
			value = ask.input?.value ?? '';
			open = true;
		}
	});

	function answer(a: Answer) {
		const pending = suite.ask;
		suite.ask = null;
		open = false;
		pending?.resolve(a);
	}
</script>

{#if ask}
	<Dialog bind:open title={ask.title} onclose={() => answer(null)}>
		{#if ask.body}<p class="text">{ask.body}</p>{/if}
		{#if ask.input}
			<label class="field">
				{ask.input.label}
				<!-- svelte-ignore a11y_autofocus -->
				<input
					class="input mono"
					bind:value
					placeholder={ask.input.placeholder}
					autofocus
					onkeydown={(e) => {
						if (e.key === 'Enter' && value.trim()) answer({ action: 'confirm', value: value.trim() });
					}}
				/>
			</label>
		{/if}
		{#snippet actions()}
			<button type="button" class="btn md outline" onclick={() => answer(null)}>Cancel</button>
			{#if ask.alt}
				<button type="button" class="btn md raised-btn" onclick={() => answer({ action: 'alt', value: value.trim() })}>{ask.alt}</button>
			{/if}
			<button
				type="button"
				class="btn md {ask.danger ? 'danger' : 'primary'}"
				disabled={!!ask.input && !value.trim()}
				onclick={() => answer({ action: 'confirm', value: value.trim() })}>{ask.confirm}</button
			>
		{/snippet}
	</Dialog>
{/if}

<style>
	.text {
		color: var(--text-2);
		font-size: 13px;
		white-space: pre-line;
		word-break: break-word;
	}
</style>
