<script lang="ts">
	import { tick } from 'svelte';
	import AgentDrawer from '../drawers/AgentDrawer.svelte';
	import EntityDrawer from '../drawers/EntityDrawer.svelte';
	import MemoryDrawer from '../drawers/MemoryDrawer.svelte';
	import { mosaic } from '../mosaic';
	import { suite } from '../suite.svelte';
	import Icon from './Icon.svelte';

	const top = $derived(suite.drawers[suite.drawers.length - 1] ?? null);
	let panel = $state<HTMLElement>();
	let opener: HTMLElement | null = null;
	let wasOpen = false;

	// Focus moves into the drawer when it opens (onto the panel, which stays while its content
	// loads) and back to what opened it when it closes.
	$effect(() => {
		const open = !!top;
		void top?.id;
		if (open && !wasOpen) opener = document.activeElement as HTMLElement | null;
		if (open) tick().then(() => panel?.focus({ preventScroll: true }));
		else if (wasOpen) opener?.focus?.({ preventScroll: true });
		wasOpen = open;
	});

	function keydown(e: KeyboardEvent) {
		if (e.key === 'Escape' && !e.defaultPrevented) {
			e.preventDefault();
			suite.closeDrawer();
		}
	}
</script>

{#if top}
	<div class="drawer" role="dialog" tabindex="-1" aria-modal="false" aria-label="{top.kind} {top.label ?? top.id}" bind:this={panel} onkeydown={keydown}>
		<div class="bar">
			{#if suite.drawers.length > 1}
				<button type="button" class="ib" aria-label="Back to {suite.drawers[suite.drawers.length - 2].label ?? suite.drawers[suite.drawers.length - 2].id}" onclick={() => suite.drawerBack()}
					><Icon name="back" /></button
				>
			{/if}
			<span class="label-caps">{top.kind}</span>
			<span class="mono faint">{top.kind === 'agent' ? '' : top.id}</span>
			<button type="button" class="ib close" aria-label="Close (Esc)" title="Close (Esc)" onclick={() => suite.closeDrawer()}><Icon name="close" /></button>
		</div>
		<div class="body">
			{#key `${top.kind}:${top.id}`}
				<!-- Each item arrives from under a pixel mosaic. -->
				<div class="content" use:mosaic>
					{#if top.kind === 'entity'}
						<EntityDrawer id={top.id} label={top.label} />
					{:else if top.kind === 'agent'}
						<AgentDrawer id={top.id} />
					{:else}
						<MemoryDrawer id={top.id} label={top.label} />
					{/if}
				</div>
			{/key}
		</div>
	</div>
{/if}

<style>
	.drawer {
		outline: none;
		position: fixed;
		top: 0;
		right: 0;
		bottom: 0;
		width: min(560px, calc(100vw - 260px));
		z-index: 15;
		display: flex;
		flex-direction: column;
		background: var(--panel);
		border-left: 1px solid var(--line);
		box-shadow: var(--shadow);
		animation: slide 0.14s cubic-bezier(0.2, 0.8, 0.2, 1);
	}

	@keyframes slide {
		from {
			transform: translateX(20px);
			opacity: 0.4;
		}
	}

	.bar {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 8px 10px 8px 20px;
		border-bottom: 1px solid var(--rule);
		font-size: 12px;
	}

	.ib {
		width: 32px;
		height: 32px;
		display: grid;
		place-items: center;
		border: 0;
		background: transparent;
		color: var(--muted);
	}

	.ib:hover {
		background: var(--hover);
		color: var(--text);
	}

	.close {
		margin-left: auto;
	}

	.content {
		position: relative;
	}

	.body {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		padding: 18px 20px 24px;
	}
</style>
