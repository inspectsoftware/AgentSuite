<script lang="ts">
	import { buckets, type Row } from '../live';
	import { suite } from '../suite.svelte';

	/**
	 * The last ten minutes as stripes, one per ten seconds: height is how many calls, colour what
	 * they were (writes in the accent, reads in sage, any failure red, idle a grey tick).
	 */
	let { rows, agent, label, height = 28, n = 60 }: { rows: readonly Row[]; agent?: string; label: string; height?: number; n?: number } = $props();

	const SPAN = 600_000;
	const b = $derived(buckets(rows, suite.now, SPAN, n, agent));
	const max = $derived(Math.max(1, ...b.map((x) => x.calls)));
	const total = $derived(b.reduce((s, x) => s + x.calls, 0));
</script>

<svg class="code" style:height="{height}px" viewBox="0 0 {n * 4} {height}" preserveAspectRatio="none" role="img" aria-label="{label}: {total} call{total === 1 ? '' : 's'} in the last 10 minutes">
	{#each b as x, i (i)}
		{@const h = x.calls ? 5 + ((height - 5) * x.calls) / max : 2}
		<rect x={i * 4} y={height - h} width="2.4" height={h} class={x.failed ? 'bad' : x.writes ? 'w' : x.calls ? 'r' : 'idle'}></rect>
	{/each}
</svg>

<style>
	.code {
		display: block;
		width: 100%;
		shape-rendering: crispEdges;
	}

	.idle {
		fill: var(--line);
	}

	.r {
		fill: var(--accent-3);
		opacity: 0.75;
	}

	.w {
		fill: var(--accent);
	}

	.bad {
		fill: var(--danger);
	}
</style>
