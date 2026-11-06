<script lang="ts">
	import type { MemoryVersion } from '../api';
	import { changedFields, sides, type Seg } from '../diff';
	import { stamp } from '../format';
	import { store } from '../store';

	/**
	 * Version history with a word diff between any two versions (inline or side by side) and
	 * one-click restore. `current` is the live item's fields; `history` the replaced versions,
	 * newest first, each with the fields it had.
	 */
	let {
		current,
		history,
		fields,
		restore
	}: {
		current: { version: number; by: string; at: string; data: Record<string, unknown> };
		history: MemoryVersion[];
		fields: string[];
		restore: (version: number) => Promise<unknown>;
	} = $props();

	const uid = $props.id();
	let from = $state<number | null>(null);
	let to = $state<number | null>(null);
	let mode = $state<'inline' | 'side'>(store.get('diff.mode') === 'side' ? 'side' : 'inline');
	let busy = $state<number | null>(null);

	const versions = $derived([{ version: current.version, changed_by: current.by, changed_at: current.at, reason: 'current', data: current.data }, ...history]);
	// By default: the newest replaced version against the current one.
	const a = $derived(versions.find((v) => v.version === from) ?? versions[1] ?? versions[0]);
	const b = $derived(versions.find((v) => v.version === to) ?? versions[0]);
	const changes = $derived(a && b ? changedFields(a.data ?? {}, b.data ?? {}, fields) : []);

	/** Who wrote a kept version: its own `updated_by` (older rows may only have `created_by`). */
	const author = (v: MemoryVersion) => String(v.data?.updated_by ?? v.data?.created_by ?? 'unknown');

	function setMode(m: 'inline' | 'side') {
		mode = m;
		store.set('diff.mode', m);
	}

	async function run(v: number) {
		busy = v;
		try {
			await restore(v);
		} finally {
			busy = null;
		}
	}
</script>

{#snippet segs(list: Seg[])}
	{#each list as s, i (i)}<span class={s.op}>{s.text}</span>{/each}
{/snippet}

<div class="hist">
	{#if history.length}
		<div class="cmp">
			<label class="pick"
				>Compare
				<select class="input" value={a?.version} onchange={(e) => (from = Number(e.currentTarget.value))} aria-label="Older version">
					{#each versions as v (v.version)}<option value={v.version}>v{v.version}{v.version === current.version ? ' (current)' : ''}</option>{/each}
				</select>
			</label>
			<label class="pick"
				>with
				<select class="input" value={b?.version} onchange={(e) => (to = Number(e.currentTarget.value))} aria-label="Newer version">
					{#each versions as v (v.version)}<option value={v.version}>v{v.version}{v.version === current.version ? ' (current)' : ''}</option>{/each}
				</select>
			</label>
			<div class="seg" role="radiogroup" aria-label="Diff layout">
				<button type="button" role="radio" aria-checked={mode === 'inline'} onclick={() => setMode('inline')}>Inline</button>
				<button type="button" role="radio" aria-checked={mode === 'side'} onclick={() => setMode('side')}>Side by side</button>
			</div>
		</div>
		<div class="diff" aria-labelledby="{uid}-h">
			<h3 id="{uid}-h" class="sr-only">Changes from v{a?.version} to v{b?.version}</h3>
			{#each changes as c (c.field)}
				<div class="field">
					<div class="label-caps">{c.field}</div>
					{#if mode === 'inline'}
						<div class="text">{@render segs(c.segs)}</div>
					{:else}
						{@const s = sides(c.segs)}
						<div class="two">
							<div class="text" aria-label="v{a?.version}">{@render segs(s.before)}</div>
							<div class="text" aria-label="v{b?.version}">{@render segs(s.after)}</div>
						</div>
					{/if}
				</div>
			{:else}
				<div class="muted small">{a?.version === b?.version ? 'Pick two different versions.' : `No differences between v${a?.version} and v${b?.version}.`}</div>
			{/each}
		</div>
	{/if}
	<ol class="rows" aria-label="Versions, newest first">
		{#each versions as v (v.version)}
			<li class="hrow" class:current={v.version === current.version}>
				<span class="mono muted v">v{v.version}</span>
				<div class="hw">
					{#if v.version === current.version}
						<span class="ellipsis">Current version</span>
						<span class="muted small">by {v.changed_by} · {stamp(v.changed_at)}</span>
					{:else}
						<!-- A kept row is that version's content; changed_by/reason tell what replaced it. -->
						<span class="ellipsis">by {author(v)}{v.data?.updated_at ? ` · ${stamp(String(v.data.updated_at))}` : ''}</span>
						<span class="muted small ellipsis">replaced by {v.changed_by} · {stamp(v.changed_at)}{v.reason && v.reason !== 'updated' ? ` (${v.reason})` : ''}</span>
					{/if}
				</div>
				{#if v.version !== current.version}
					<button type="button" class="btn sm outline" onclick={() => ((from = v.version), (to = current.version))}>Compare</button>
					<button type="button" class="btn sm outline" disabled={busy !== null} title="Write this version's content as a new version" onclick={() => run(v.version)}>
						{#if busy === v.version}<span class="spin"></span>{/if}Restore
					</button>
				{/if}
			</li>
		{/each}
	</ol>
</div>

<style>
	.hist {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.cmp {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px;
	}

	.pick {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		font-family: var(--font-mono);
		font-size: 11px;
		font-weight: 500;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--faint);
	}

	.pick .input {
		height: 32px;
		width: auto;
		font-family: var(--font-mono);
		font-size: 12px;
	}

	/* Square segments on one line; the chosen one takes the accent. */
	.seg {
		display: inline-flex;
		margin-left: auto;
	}

	.seg button {
		height: 28px;
		padding: 0 10px;
		border: 1px solid var(--line);
		background: transparent;
		color: var(--muted);
		font-family: var(--font-mono);
		font-size: 11px;
		font-weight: 500;
		letter-spacing: 0.06em;
		text-transform: uppercase;
	}

	.seg button + button {
		margin-left: -1px;
	}

	.seg button:hover {
		color: var(--text);
	}

	.seg button[aria-checked='true'] {
		position: relative;
		background: var(--accent-tint);
		color: var(--accent);
		border-color: var(--accent-2);
	}

	.diff {
		display: flex;
		flex-direction: column;
		gap: 10px;
		background: var(--ground);
		border: 1px solid var(--rule);
		padding: 12px;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 4px;
	}

	.text {
		font-size: 13px;
		color: var(--text-2);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		line-height: 1.55;
	}

	.two {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 12px;
	}

	.two .text + .text {
		border-left: 1px solid var(--rule);
		padding-left: 12px;
	}

	/* A deleted run right before its replacement keeps a gap, so "the views" never reads "theviews". */
	.add,
	.del {
		color: var(--text);
		padding: 0 2px;
		margin: 0 1px;
	}

	.add {
		background: var(--diff-add);
	}

	.del {
		background: var(--diff-del);
		text-decoration: line-through;
		text-decoration-color: color-mix(in srgb, var(--danger) 80%, transparent);
	}

	/* Versions sharing hairlines: the gap shows the rule behind them. */
	.rows {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 1px;
		background: var(--rule);
		border: 1px solid var(--rule);
	}

	.hrow {
		display: flex;
		align-items: center;
		gap: 10px;
		background: var(--panel);
		padding: 10px 12px;
	}

	.hrow .v {
		flex: 0 0 32px;
		font-size: 12px;
		font-variant-numeric: tabular-nums;
	}

	.hw {
		display: flex;
		flex-direction: column;
		min-width: 0;
		flex: 1;
		font-size: 13px;
	}

	.small {
		font-size: 12px;
	}
</style>
