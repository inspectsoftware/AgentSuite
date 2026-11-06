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
		refresh: [{ d: 'M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7' }],
		// The Border: a peak's contour rings and the stem to its handle.
		map: [
			{ d: 'M3 17.5a9 3 0 1 0 18 0a9 3 0 1 0-18 0' },
			{ d: 'M6.5 14a5.5 2 0 1 0 11 0a5.5 2 0 1 0-11 0' },
			{ d: 'M10 10.8a2 .8 0 1 0 4 0a2 .8 0 1 0-4 0' },
			{ d: 'M12 10V5.5' },
			{ r: [10.5, 2.5, 3, 3, 0], fill: true }
		],
		graph: [{ c: [5, 6, 2] }, { c: [18, 6, 2] }, { c: [12, 13, 2.5] }, { c: [6, 19, 2] }, { c: [18, 18, 2] }, { d: 'M6.4 7.6l3.8 3.8M16.6 7.5l-3 3.6M10.4 14.8l-3 2.6M13.9 14.6l2.6 2.1' }],
		tasks: [{ r: [3, 4, 5, 16, 1.5] }, { r: [9.5, 4, 5, 10, 1.5] }, { r: [16, 4, 5, 13, 1.5] }],
		files: [{ d: 'M6 3h8l4 4v14H6z' }, { d: 'M14 3v4h4' }],
		approvals: [{ d: 'M12 3l7 3v5c0 4.5-3 8-7 10-4-2-7-5.5-7-10V6z' }, { d: 'M9 12l2 2 4-4' }],
		inbox: [{ d: 'M4 13l2.5-7h11L20 13v6H4z' }, { d: 'M4 13h4.5l1.5 2.5h4l1.5-2.5H20' }],
		envs: [{ d: 'M12 3l8 4.5v9L12 21l-8-4.5v-9z' }, { d: 'M4 7.5l8 4.5 8-4.5M12 12v9' }],
		plugins: [{ d: 'M9 3v5M15 3v5' }, { d: 'M6 8h12v3a6 6 0 0 1-12 0z' }, { d: 'M12 17v4' }],
		back: [{ d: 'M15 6l-6 6 6 6' }],
		check: [{ d: 'M5 12.5l4.5 4.5L19 7.5' }],
		edit: [{ d: 'M4 20h4L19 9l-4-4L4 16z' }],
		ask: [{ d: 'M4 5h16v11H9l-5 4z' }, { d: 'M10 9a2 2 0 1 1 2.5 1.9c-.4.2-.5.5-.5.9M12 13.6v.1' }],
		open: [{ d: 'M14 4h6v6M20 4l-9 9M18 14v5H5V6h5' }],
		focus: [{ c: [12, 12, 3] }, { d: 'M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5' }]
	};
</script>

<script lang="ts">
	let { name, size = 16, stroke = 1.6 }: { name: keyof typeof ICONS | string; size?: number; stroke?: number } = $props();
	const shapes = $derived(ICONS[name] ?? []);
</script>

<!-- Square caps and corners: the instrument look. -->
<svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width={stroke} stroke-linecap="square" stroke-linejoin="miter" aria-hidden="true">
	{#each shapes as s, i (i)}
		{#if 'd' in s}
			<path d={s.d} fill={name === 'play' ? 'currentColor' : 'none'} />
		{:else if 'c' in s}
			<circle cx={s.c[0]} cy={s.c[1]} r={s.c[2]} />
		{:else}
			<rect x={s.r[0]} y={s.r[1]} width={s.r[2]} height={s.r[3]} fill={s.fill ? 'currentColor' : 'none'} stroke={s.fill ? 'none' : 'currentColor'} />
		{/if}
	{/each}
</svg>
