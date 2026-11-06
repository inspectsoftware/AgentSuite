<script lang="ts">
	import '../app.css';
	import { onMount, tick } from 'svelte';
	import AskDialog from '../lib/components/AskDialog.svelte';
	import Banner from '../lib/components/Banner.svelte';
	import Dock from '../lib/components/Dock.svelte';
	import Drawer from '../lib/components/Drawer.svelte';
	import Palette from '../lib/components/Palette.svelte';
	import Sidebar from '../lib/components/Sidebar.svelte';
	import Toasts from '../lib/components/Toasts.svelte';
	import { SHORTCUTS, suite } from '../lib/suite.svelte';
	import { term } from '../lib/term.svelte';
	import Agents from '../lib/views/Agents.svelte';
	import Approvals from '../lib/views/Approvals.svelte';
	import Border from '../lib/views/Border.svelte';
	import Envs from '../lib/views/Envs.svelte';
	import Files from '../lib/views/Files.svelte';
	import Inbox from '../lib/views/Inbox.svelte';
	import Live from '../lib/views/Live.svelte';
	import BrainMap from '../lib/views/Map.svelte';
	import Memories from '../lib/views/Memories.svelte';
	import Plugins from '../lib/views/Plugins.svelte';
	import Settings from '../lib/views/Settings.svelte';
	import Tasks from '../lib/views/Tasks.svelte';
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

	// Ctrl/Cmd+K palette, Ctrl+1–9 and Ctrl+0 views, Ctrl+` terminal. Esc closes the drawer even
	// when the focus has moved to the view behind it (what had the focus handles Esc first).
	function keydown(e: KeyboardEvent) {
		if (e.key === 'Escape' && !e.defaultPrevented && suite.drawers.length && !document.querySelector('dialog[open]')) {
			e.preventDefault();
			suite.closeDrawer();
			return;
		}
		if (!(e.ctrlKey || e.metaKey) || e.altKey || suite.ask) return;
		const key = e.key.toLowerCase();
		if (key === 'k') {
			e.preventDefault();
			suite.palette = !suite.palette;
		} else if (/^[0-9]$/.test(key) && !e.metaKey) {
			e.preventDefault();
			suite.palette = false;
			suite.view = SHORTCUTS[(Number(key) + 9) % 10];
		} else if (key === '`' && !e.metaKey) {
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
	<main class="main grid-bg">
		<Banner />
		<div class="view">
			{#if suite.view === 'live'}
				<Live />
			{:else if suite.view === 'map'}
				{#if suite.mapMode === '3d'}<Border />{:else}<BrainMap />{/if}
			{:else if suite.view === 'memories'}
				<Memories />
			{:else if suite.view === 'tasks'}
				<Tasks />
			{:else if suite.view === 'files'}
				<Files />
			{:else if suite.view === 'timeline'}
				<Timeline />
			{:else if suite.view === 'agents'}
				<Agents />
			{:else if suite.view === 'approvals'}
				<Approvals />
			{:else if suite.view === 'inbox'}
				<Inbox />
			{:else if suite.view === 'envs'}
				<Envs />
			{:else if suite.view === 'plugins'}
				<Plugins />
			{:else}
				<Settings />
			{/if}
		</div>
		<Dock />
	</main>
</div>
<Drawer />
<Palette />
<AskDialog />
<Toasts />

<style>
	.app {
		display: grid;
		grid-template-columns: 224px minmax(0, 1fr);
		height: 100%;
	}

	.main {
		display: flex;
		flex-direction: column;
		gap: 20px;
		padding: 26px 28px 0;
		min-width: 0;
		min-height: 0;
	}

	.view {
		flex: 1;
		min-height: 0;
	}
</style>
