<script lang="ts">
	import type { Snippet } from 'svelte';
	import { suite } from '../suite.svelte';
	import Icon from './Icon.svelte';

	let { title, subtitle, search = true, children }: { title: string; subtitle: string; search?: boolean; children?: Snippet } = $props();
	let query = $state('');
</script>

<header class="head">
	<div class="titles">
		<h1>{title}</h1>
		<div class="sub">{subtitle}</div>
	</div>
	{#if search}
		<form
			class="search"
			role="search"
			onsubmit={(e) => {
				e.preventDefault();
				if (query.trim()) suite.globalSearch(query.trim());
			}}
		>
			<Icon name="search" stroke={2} />
			<label class="sr-only" for="global-search">Search memories</label>
			<input id="global-search" data-search type="search" placeholder="Search memories" bind:value={query} autocomplete="off" />
			<kbd>Ctrl K</kbd>
		</form>
	{/if}
	{@render children?.()}
</header>

<style>
	.head {
		container-type: inline-size;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 12px;
	}

	.titles {
		display: flex;
		flex-direction: column;
		gap: 2px;
		margin-right: auto;
	}

	h1 {
		font-size: 22px;
		font-weight: 700;
		letter-spacing: -0.01em;
	}

	.sub {
		color: var(--muted);
		font-size: 13px;
	}

	.search {
		display: flex;
		align-items: center;
		gap: 8px;
		background: var(--panel);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 0 10px;
		height: 40px;
		min-width: 260px;
		color: var(--muted);
	}

	.search:focus-within {
		border-color: var(--primary);
	}

	input {
		flex: 1;
		background: transparent;
		border: 0;
		color: var(--text);
		font-size: 13px;
		outline: none;
		min-width: 0;
	}

	input::placeholder {
		color: var(--faint);
	}

	kbd {
		font: inherit;
		font-size: 11px;
		border: 1px solid var(--line);
		border-radius: 4px;
		padding: 1px 5px;
	}
</style>
