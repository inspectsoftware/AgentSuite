<script lang="ts">
	import { span } from '../format';
	import { SHORTCUTS, suite, VIEWS } from '../suite.svelte';
	import Icon from './Icon.svelte';

	const s = $derived(suite.status);
</script>

<nav aria-label="Main" class="side">
	<div class="brand">
		<svg width="28" height="28" viewBox="0 0 28 28" aria-hidden="true">
			<rect x="1" y="1" width="26" height="26" rx="8" fill="none" stroke="#45D6A0" stroke-width="1.5"></rect>
			<circle cx="10" cy="11" r="2.4" fill="#45D6A0"></circle>
			<circle cx="18" cy="11" r="2.4" fill="#7AB0FF"></circle>
			<circle cx="14" cy="18.5" r="2.4" fill="#F0A35E"></circle>
			<path class="links" d="M10 11L18 11M10 11L14 18.5M18 11L14 18.5" stroke-width="1.2"></path>
		</svg>
		<span>AgentSuite</span>
	</div>

	{#each VIEWS as v (v.id)}
		{@const k = SHORTCUTS.indexOf(v.id)}
		<button
			type="button"
			class="nav"
			aria-current={suite.view === v.id ? 'page' : undefined}
			title={k < 0 ? v.label : `${v.label} (Ctrl+${(k + 1) % 10})`}
			onclick={() => (suite.view = v.id)}
		>
			<Icon name={v.id} size={18} />
			{v.label}
			{#if v.id === 'live' && suite.online !== null}
				<span class="dot end" class:on={suite.online} class:off={!suite.online} aria-label={suite.online ? 'daemon running' : 'daemon stopped'}></span>
			{/if}
			{#if v.id === 'agents' && suite.sessions.length}
				<span class="badge end" aria-label="{suite.sessions.length} connected">{suite.sessions.length}</span>
			{/if}
			{#if v.id === 'approvals' && suite.pending}
				<span class="badge end ask" aria-label="{suite.pending} waiting for you">{suite.pending}</span>
			{/if}
			{#if v.id === 'inbox' && suite.inbox}
				<span class="badge end" aria-label="{suite.inbox} items">{suite.inbox}</span>
			{/if}
		</button>
	{/each}

	<div class="daemon" aria-live="polite">
		{#if suite.online}
			<div class="state"><span class="dot on"></span>Daemon running</div>
			<div class="mono">{s?.addr ?? ''}</div>
			<div>v{s?.version ?? suite.version}{s ? ` · up ${span(s.uptime_secs, true)}` : ''}</div>
		{:else if suite.online === false}
			<div class="state"><span class="dot off"></span>Daemon stopped</div>
			<div>Agents cannot reach the brain.</div>
			<button type="button" class="btn md primary" disabled={suite.starting} onclick={() => suite.startDaemon()}>
				{#if suite.starting}<span class="spin"></span>Starting…{:else}<Icon name="play" size={14} />Start daemon{/if}
			</button>
		{:else}
			<div class="state"><span class="dot"></span>Checking…</div>
		{/if}
	</div>
</nav>

<style>
	.side {
		background: var(--sidebar);
		border-right: 1px solid var(--border-soft);
		padding: 20px 14px;
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-height: 0;
		overflow-y: auto;
	}

	.brand {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 4px 10px 20px;
		font-weight: 700;
		font-size: 16px;
		letter-spacing: -0.01em;
	}

	.links {
		stroke: var(--line);
	}

	.nav {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 40px;
		padding: 8px 12px;
		border-radius: 8px;
		border: 0;
		background: transparent;
		color: var(--muted);
		text-align: left;
		font-size: 14px;
	}

	.nav:hover {
		color: var(--text);
		background: color-mix(in srgb, var(--hover) 60%, transparent);
	}

	.nav[aria-current='page'] {
		background: var(--hover);
		color: var(--text);
		font-weight: 600;
	}

	.end {
		margin-left: auto;
	}

	.badge {
		font-size: 12px;
		color: var(--muted);
		background: var(--hover);
		border-radius: 10px;
		padding: 1px 8px;
		font-weight: 500;
	}

	.nav[aria-current='page'] .badge {
		background: var(--raised);
	}

	.badge.ask {
		background: var(--warning-bg);
		color: var(--warning);
		font-weight: 600;
	}

	.daemon {
		margin-top: auto;
		padding: 12px;
		border: 1px solid var(--border-soft);
		border-radius: 10px;
		display: flex;
		flex-direction: column;
		gap: 6px;
		font-size: 12px;
		color: var(--muted);
	}

	.daemon .btn {
		margin-top: 4px;
	}

	.state {
		display: flex;
		align-items: center;
		gap: 8px;
		color: var(--text);
		font-weight: 600;
		font-size: 13px;
	}
</style>
