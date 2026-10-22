<script lang="ts">
	import '../app.css';
	import { onMount, tick } from 'svelte';
	import AskDialog from '../lib/components/AskDialog.svelte';
	import Banner from '../lib/components/Banner.svelte';
	import Dock from '../lib/components/Dock.svelte';
	import Sidebar from '../lib/components/Sidebar.svelte';
	import Toasts from '../lib/components/Toasts.svelte';
	import { suite, VIEWS } from '../lib/suite.svelte';
	import { term } from '../lib/term.svelte';
	import Agents from '../lib/views/Agents.svelte';
	import Live from '../lib/views/Live.svelte';
	import Memories from '../lib/views/Memories.svelte';
	import Settings from '../lib/views/Settings.svelte';
	import Timeline from '../lib/views/Timeline.svelte';

	onMount(() => {
		term.init();
		suite.init();
	});

	async function focus(selector: string) {
		await tick();
		const el = document.querySelector<HTMLInputElement>(selector);
		el?.focus();
		el?.select();
	}

	// Ctrl+K search, Ctrl+1–5 views, Ctrl+` terminal.
	function keydown(e: KeyboardEvent) {
		if (!e.ctrlKey || e.altKey || e.metaKey || suite.ask) return;
		const key = e.key.toLowerCase();
		if (key === 'k') {
			e.preventDefault();
			if (!document.querySelector('[data-search]')) suite.view = 'memories';
			focus('[data-search]');
		} else if (/^[1-5]$/.test(key)) {
			e.preventDefault();
			suite.view = VIEWS[Number(key) - 1].id;
		} else if (key === '`') {
			e.preventDefault();
			const opening = !suite.dockOpen || suite.dockTab !== 'terminal';
			suite.setDock(opening, 'terminal');
			if (opening) focus('#term-input');
		}
	}
</script>

<svelte:window onkeydown={keydown} />

<div class="app">
	<Sidebar />
	<main class="main">
		<Banner />
		<div class="view">
			{#if suite.view === 'live'}
				<Live />
			{:else if suite.view === 'memories'}
				<Memories />
			{:else if suite.view === 'timeline'}
				<Timeline />
			{:else if suite.view === 'agents'}
				<Agents />
			{:else}
				<Settings />
			{/if}
		</div>
		<Dock />
	</main>
</div>
<AskDialog />
<Toasts />

<style>
	.app {
		display: grid;
		grid-template-columns: 232px minmax(0, 1fr);
		height: 100%;
	}

	.main {
		display: flex;
		flex-direction: column;
		gap: 20px;
		padding: 24px 28px 0;
		min-width: 0;
		min-height: 0;
	}

	.view {
		flex: 1;
		min-height: 0;
	}
</style>
