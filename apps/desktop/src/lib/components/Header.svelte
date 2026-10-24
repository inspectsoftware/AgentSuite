<script lang="ts">
	import type { Snippet } from 'svelte';
	import { suite } from '../suite.svelte';
	import Icon from './Icon.svelte';

	let { title, subtitle, search = true, children }: { title: string; subtitle: string; search?: boolean; children?: Snippet } = $props();
</script>

<header class="head">
	<div class="titles">
		<h1>{title}</h1>
		<div class="sub">{subtitle}</div>
	</div>
	{#if search}
		<!-- Opens the command palette (Ctrl+K), which searches everything. -->
		<button type="button" class="search" aria-keyshortcuts="Control+K" onclick={() => (suite.palette = true)}>
			<Icon name="search" stroke={2} />
			<span class="ph">Search memories, agents, everything</span>
			<kbd>Ctrl K</kbd>
		</button>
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
		text-align: left;
	}

	.search:hover {
		border-color: var(--line);
	}

	.ph {
		flex: 1;
		color: var(--faint);
		font-size: 13px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	kbd {
		font: inherit;
		font-size: 11px;
		border: 1px solid var(--line);
		border-radius: 4px;
		padding: 1px 5px;
	}
</style>
