/**
 * A pixel-mosaic reveal: the element appears from under a grid of blocks that drop out in a
 * random order (about 220 ms). Nothing under `prefers-reduced-motion`. The element must be
 * positioned (relative or absolute): the blocks are a canvas laid over it.
 */
export function mosaic(el: HTMLElement): { destroy: () => void } {
	if (matchMedia('(prefers-reduced-motion: reduce)').matches) return { destroy: () => {} };
	const c = document.createElement('canvas');
	const w = el.clientWidth;
	const h = Math.min(el.clientHeight, 900);
	const dpr = devicePixelRatio || 1;
	c.width = Math.max(1, Math.round(w * dpr));
	c.height = Math.max(1, Math.round(h * dpr));
	c.setAttribute('aria-hidden', 'true');
	c.style.position = 'absolute';
	c.style.left = '0';
	c.style.top = '0';
	c.style.width = `${w}px`;
	c.style.height = `${h}px`;
	c.style.pointerEvents = 'none';
	c.style.zIndex = '5';
	el.appendChild(c);
	const ctx = c.getContext('2d');
	const ground = getComputedStyle(el).getPropertyValue('--panel').trim() || '#151515';
	const size = Math.round(10 * dpr);
	const cols = Math.ceil(c.width / size);
	const rows = Math.ceil(c.height / size);
	// Each block's moment to go, in [0, 1): random, a little earlier towards the top left.
	const at = Float32Array.from({ length: cols * rows }, (_, k) => Math.random() * 0.75 + (((k % cols) / cols + Math.floor(k / cols) / rows) / 2) * 0.25);
	const t0 = performance.now();
	let raf = 0;
	const step = () => {
		const t = (performance.now() - t0) / 220;
		if (!ctx || t >= 1) return void c.remove();
		ctx.clearRect(0, 0, c.width, c.height);
		ctx.fillStyle = ground;
		for (let k = 0; k < at.length; k++) if (at[k] > t) ctx.fillRect((k % cols) * size, Math.floor(k / cols) * size, size, size);
		raf = requestAnimationFrame(step);
	};
	step();
	return {
		destroy: () => {
			cancelAnimationFrame(raf);
			c.remove();
		}
	};
}
