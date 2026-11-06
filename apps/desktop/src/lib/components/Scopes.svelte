<script lang="ts" module>
	/** What a scope lets an agent do, in a few words. */
	export function scopeText(s: string): string {
		const [head, rest] = [s.split(':')[0], s.split(':').slice(1).join(':')];
		switch (head) {
			case 'brain':
				return rest === 'read' ? 'Search and read the brain' : rest === 'write' ? 'Write memories, entities and links' : s;
			case 'files':
				return `Read and write the ${rest} workspace`;
			case 'env':
				return rest === 'exec' ? 'Run commands in environments' : rest === 'network' ? 'Environments with network access' : s;
			case 'plugins':
				return 'Write new plugins (each still needs your approval)';
			case 'connector':
				return `Use the ${rest} connector`;
			default:
				return s;
		}
	}
</script>

<script lang="ts">
	import { api } from '../api';
	import { suite } from '../suite.svelte';

	/** An agent's scopes as switches; each change is granted or revoked at once. */
	let { agent, scopes, available, onchange }: { agent: string; scopes: string[]; available: string[]; onchange?: (scopes: string[]) => void } = $props();

	let busy = $state<string | null>(null);
	const all = $derived([...new Set([...available, ...scopes])].sort((a, b) => Number(a.startsWith('files:')) - Number(b.startsWith('files:')) || a.localeCompare(b)));

	/**
	 * Grants or revokes `scope` as its switch now says. While one change runs the switches are
	 * aria-disabled, not disabled: a disabled switch would drop the keyboard focus to the page.
	 */
	async function toggle(scope: string, input: HTMLInputElement) {
		if (busy !== null) {
			input.checked = scopes.includes(scope);
			return;
		}
		const on = input.checked;
		busy = scope;
		try {
			const r = await api<{ agent: string; scopes: string[] }>('POST', `/api/agents/${encodeURIComponent(agent)}/scopes`, on ? { grant: [scope] } : { revoke: [scope] });
			suite.toast(on ? `${agent} may now ${scopeText(scope).toLowerCase()}` : `Took ${scope} from ${agent}`);
			onchange?.(r.scopes);
		} catch (e) {
			suite.fail(e);
			input.checked = scopes.includes(scope);
		} finally {
			busy = null;
		}
	}
</script>

<ul class="scopes" aria-label="Scopes of {agent}">
	{#each all as s (s)}
		<li>
			<label class="sw">
				<input type="checkbox" role="switch" checked={scopes.includes(s)} aria-disabled={busy !== null} aria-busy={busy === s} onchange={(e) => toggle(s, e.currentTarget)} />
				<span class="mono">{s}</span>
				<span class="muted">{scopeText(s)}</span>
				{#if busy === s}<span class="spin"></span>{/if}
			</label>
		</li>
	{:else}
		<li class="muted">No scopes to grant.</li>
	{/each}
</ul>

<style>
	.scopes {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		border-top: 1px solid var(--rule);
	}

	/* Ruled rows; --hover shows on the raised rows Settings puts this in as well. */
	.scopes > li {
		border-bottom: 1px solid var(--border-soft);
	}

	.scopes > li.muted {
		padding: 8px;
	}

	.sw {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 32px;
		padding: 0 8px;
		font-size: 13px;
		min-width: 0;
		cursor: pointer;
	}

	.sw:hover {
		background: var(--hover);
	}

	.sw input {
		width: 18px;
		height: 18px;
		flex: 0 0 18px;
	}

	.mono {
		font-size: 12px;
		white-space: nowrap;
	}

	.muted {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 12px;
	}
</style>
