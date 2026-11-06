<script lang="ts">
	import type { Snippet } from 'svelte';
	import { suite } from '../suite.svelte';
	import Icon from './Icon.svelte';

	let { title, subtitle, search = true, children }: { title: string; subtitle?: string; search?: boolean; children?: Snippet } = $props();
</script>

<header class="head">
	<div class="titles">
		<h1>{title}</h1>
		{#if subtitle}<div class="sub">{subtitle}</div>{/if}
	</div>
	{#if search}
		<!-- Opens the command palette (Ctrl+K), which searches everything. -->
		<button type="button" class="search" aria-keyshortcuts="Control+K" onclick={() => (suite.palette = true)}>
			<Icon name="search" />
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
		gap: 10px;
	}

	/* The titles give way first (the line under the title ellipsizes), so the actions stay on one row. */
	.titles {
		display: flex;
		flex-direction: column;
		gap: 4px;
		flex: 1 1 240px;
		margin-right: auto;
		min-width: 0;
	}

	h1 {
		font-size: 26px;
		font-weight: 400;
		line-height: 1.1;
		letter-spacing: -0.02em;
	}

	.sub {
		color: var(--muted);
		font-size: 13px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.search {
		display: flex;
		align-items: center;
		gap: 9px;
		background: var(--panel);
		border: 1px solid var(--line);
		padding: 0 10px;
		height: 36px;
		flex: 0 1 260px;
		min-width: 150px;
		color: var(--faint);
		text-align: left;
		transition: border-color 0.12s;
	}

	/* A narrow header keeps the search as its icon and shortcut. */
	@container (max-width: 860px) {
		.search {
			flex: none;
			min-width: 0;
		}

		.ph {
			display: none;
		}
	}

	.search:hover {
		border-color: var(--control);
	}

	.ph {
		flex: 1;
		font-size: 13px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	kbd {
		font-family: var(--font-mono);
		font-size: 11px;
		border: 1px solid var(--line);
		padding: 1px 5px;
		color: var(--faint);
	}
</style>
