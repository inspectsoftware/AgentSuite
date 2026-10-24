<script lang="ts">
	import type { PluginReview } from '../api';
	import { capText, lineCount, pretty } from '../plugins';
	import CodeView from './CodeView.svelte';

	/** What a plugin version asks for and is made of, as its approval holds it: the human reads this before approving. */
	let { r, max = '60vh' }: { r: PluginReview; max?: string } = $props();

	const FILE: Record<string, string> = { rust: 'src/lib.rs', python: 'app.py', js: 'plugin.js' };
	const caps = $derived(r.capabilities ?? []);
	const source = $derived(r.source ?? '');
</script>

<div class="rev">
	{#if r.description}
		<p class="desc"><span class="from" title="Written by the plugin's author: read it as a claim, not a fact">plugin says</span>{r.description}</p>
	{/if}
	<div class="facts small muted">
		{#if r.tool}<span>tool <span class="mono">{r.tool}</span></span>{/if}
		{#if r.language}<span>{r.language}{r.version ? ` · v${r.version}` : ''}</span>{/if}
		{#if r.built_with}<span>built with {r.built_with}</span>{/if}
		{#if r.sha256}<span class="mono" title="sha256 of language, source and manifest: {r.sha256}">sha256 {r.sha256.slice(0, 12)}…</span>{/if}
	</div>

	<section aria-label="Capabilities">
		<h4 class="label-caps">Capabilities it asks for</h4>
		{#if caps.length}
			<ul class="caps">
				{#each caps as c (c)}
					<li><span class="cap mono" class:net={c === 'http-fetch'} class:write={c === 'brain-remember' || c === 'files-write'}>{c}</span><span>{capText(c)}</span></li>
				{/each}
			</ul>
		{:else}
			<p class="small">None: it can only compute on the input it is given and return a result.</p>
		{/if}
		{#if r.http_allow?.length}
			<p class="small">May fetch from: {#each r.http_allow as d (d)}<span class="dom mono">{d}</span>{/each}</p>
		{/if}
	</section>

	<section aria-label="Manifest">
		<h4 class="label-caps">Manifest</h4>
		<pre class="pre">{pretty(r.manifest ?? { capabilities: caps, http_allow: r.http_allow ?? [] })}</pre>
	</section>

	<section aria-label="Source">
		<h4 class="label-caps">Source · <span class="mono file">{FILE[r.language ?? ''] ?? 'source'}</span> · {lineCount(source)} lines</h4>
		{#if source}<CodeView text={source} label="Source of {r.plugin ?? 'the plugin'}" {max} />{:else}<p class="small muted">No source kept for this version.</p>{/if}
	</section>

	{#if r.input_schema}
		<details>
			<summary class="small">Input schema</summary>
			<pre class="pre">{pretty(r.input_schema)}</pre>
		</details>
	{/if}
</div>

<style>
	.rev {
		display: flex;
		flex-direction: column;
		gap: 12px;
		min-width: 0;
	}

	h4 {
		margin: 0;
	}

	.file {
		text-transform: none;
		letter-spacing: 0;
	}

	section {
		display: flex;
		flex-direction: column;
		gap: 6px;
		min-width: 0;
	}

	.desc {
		font-size: 13px;
		color: var(--text-2);
		overflow-wrap: anywhere;
		margin: 0;
	}

	.from {
		font-size: 11px;
		font-weight: 600;
		padding: 1px 7px;
		border-radius: 9px;
		margin-right: 8px;
		background: var(--warning-bg);
		color: var(--warning);
	}

	.facts {
		display: flex;
		flex-wrap: wrap;
		gap: 4px 14px;
	}

	.small {
		font-size: 12px;
		margin: 0;
	}

	.caps {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 4px;
		font-size: 13px;
	}

	.caps li {
		display: flex;
		align-items: baseline;
		gap: 10px;
	}

	.cap {
		flex: 0 0 auto;
		min-width: 120px;
		font-size: 12px;
		padding: 1px 7px;
		border-radius: 4px;
		background: var(--hover);
		color: var(--text-2);
	}

	.cap.write {
		background: var(--primary-soft);
		color: var(--primary-soft-text);
	}

	.cap.net {
		background: var(--warning-bg);
		color: var(--warning);
	}

	.dom {
		font-size: 12px;
		padding: 1px 6px;
		margin-left: 6px;
		border-radius: 4px;
		background: var(--hover);
	}

	summary {
		cursor: pointer;
		color: var(--muted);
	}

	details .pre {
		margin-top: 6px;
	}
</style>
