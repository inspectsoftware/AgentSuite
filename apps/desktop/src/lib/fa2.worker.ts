// ForceAtlas2 off the UI thread. Our own worker (not the library's blob-URL one), so the app's
// CSP keeps `script-src 'self'` with no `blob:`. In: {nodes, edges, ms} as graphology's FA2
// matrices (10 floats per node, 3 per edge). Out, every ~40 ms of work: {pos (x,y per node), done}.
// It stops when the nodes barely move any more or the time budget `ms` is spent.

import iterate from 'graphology-layout-forceatlas2/iterate.js';

const PPN = 10;

self.onmessage = (e: MessageEvent<{ nodes: Float32Array; edges: Float32Array; ms: number }>) => {
	const { nodes, edges, ms } = e.data;
	const order = nodes.length / PPN;
	// graphology-layout-forceatlas2's inferSettings, plus its defaults.
	const settings = {
		linLogMode: false,
		outboundAttractionDistribution: false,
		adjustSizes: false,
		edgeWeightInfluence: 1,
		scalingRatio: 10,
		strongGravityMode: true,
		gravity: 0.05,
		slowDown: 1 + Math.log(Math.max(1, order)),
		barnesHutOptimize: order > 2000,
		barnesHutTheta: 0.5
	};
	const start = performance.now();
	const step = () => {
		const t0 = performance.now();
		let moved = 0;
		const before = new Float32Array(order * 2);
		for (let i = 0; i < order; i++) {
			before[2 * i] = nodes[i * PPN];
			before[2 * i + 1] = nodes[i * PPN + 1];
		}
		do iterate(settings, nodes, edges);
		while (performance.now() - t0 < 40);
		const pos = new Float32Array(order * 2);
		let minX = Infinity;
		let maxX = -Infinity;
		for (let i = 0; i < order; i++) {
			const x = (pos[2 * i] = nodes[i * PPN]);
			const y = (pos[2 * i + 1] = nodes[i * PPN + 1]);
			moved += Math.hypot(x - before[2 * i], y - before[2 * i + 1]);
			minX = Math.min(minX, x);
			maxX = Math.max(maxX, x);
		}
		// Settled: the average node moved less than 0.05 % of the layout's width in this batch.
		const settled = order === 0 || moved / order < (maxX - minX) * 0.0005;
		const done = settled || performance.now() - start > ms;
		postMessage({ pos, done }, { transfer: [pos.buffer] });
		if (!done) setTimeout(step, 0);
	};
	step();
};
