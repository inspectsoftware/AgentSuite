<script lang="ts" module>
	type Shape = { d: string } | { c: [number, number, number] } | { r: [number, number, number, number, number]; fill?: boolean };

	// 24×24 line icons from the design.
	const ICONS: Record<string, Shape[]> = {
		live: [{ d: 'M3 12h4l3-8 4 16 3-8h4' }],
		memories: [{ c: [6, 7, 2.5] }, { c: [18, 7, 2.5] }, { c: [12, 17, 2.5] }, { d: 'M8 8l3 7M16 8l-3 7M8.5 7h7' }],
		timeline: [{ c: [12, 12, 8.5] }, { d: 'M12 7v5l3 2' }],
		agents: [
			{ c: [9, 8, 3.5] },
			{ d: 'M2.5 20c.8-3.6 3.4-5.5 6.5-5.5s5.7 1.9 6.5 5.5' },
			{ c: [17.5, 9, 2.5] },
			{ d: 'M17 14.5c2.3.2 4 1.8 4.5 4.5' }
		],
		settings: [{ c: [12, 12, 3] }, { d: 'M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M5.3 18.7l2.1-2.1M16.6 7.4l2.1-2.1' }],
		search: [{ c: [11, 11, 7] }, { d: 'M20 20l-3.5-3.5' }],
		sync: [{ d: 'M4 12a8 8 0 0 1 14-5.3M20 12a8 8 0 0 1-14 5.3' }, { d: 'M18 3v4h-4M6 21v-4h4' }],
		snapshot: [{ r: [3, 6, 18, 14, 2] }, { c: [12, 13, 3.5] }, { d: 'M8 6l1.5-2h5L16 6' }],
		folder: [{ d: 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z' }],
		stop: [{ r: [6, 6, 12, 12, 2], fill: true }],
		play: [{ d: 'M8 5.5v13l10.5-6.5z' }],
		plus: [{ d: 'M12 5v14M5 12h14' }],
		chevron: [{ d: 'M6 15l6-6 6 6' }],
		terminal: [{ d: 'M4 17l6-5-6-5M12 19h8' }],
		close: [{ d: 'M6 6l12 12M18 6L6 18' }],
		copy: [{ r: [9, 9, 11, 11, 2] }, { d: 'M5 15V5a2 2 0 0 1 2-2h10' }],
		refresh: [{ d: 'M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7' }]
	};
</script>

<script lang="ts">
	let { name, size = 16, stroke = 1.8 }: { name: keyof typeof ICONS | string; size?: number; stroke?: number } = $props();
	const shapes = $derived(ICONS[name] ?? []);
</script>

<svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width={stroke} stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
	{#each shapes as s, i (i)}
		{#if 'd' in s}
			<path d={s.d} fill={name === 'play' ? 'currentColor' : 'none'} />
		{:else if 'c' in s}
			<circle cx={s.c[0]} cy={s.c[1]} r={s.c[2]} />
		{:else}
			<rect x={s.r[0]} y={s.r[1]} width={s.r[2]} height={s.r[3]} rx={s.r[4]} fill={s.fill ? 'currentColor' : 'none'} stroke={s.fill ? 'none' : 'currentColor'} />
		{/if}
	{/each}
</svg>
