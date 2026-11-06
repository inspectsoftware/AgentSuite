<script lang="ts">
	let { size = 26 }: { size?: number } = $props();
</script>

<!-- Atoma's mark: a peak of The Border, three contour rings with the stem to its handle. -->
<svg width={size} height={size} viewBox="0 0 28 28" aria-hidden="true">
	<rect class="frame" x="0.75" y="0.75" width="26.5" height="26.5"></rect>
	<ellipse class="ring dim" cx="14" cy="20" rx="9.5" ry="3.4"></ellipse>
	<ellipse class="ring" cx="14" cy="16.6" rx="6.4" ry="2.4"></ellipse>
	<ellipse class="ring" cx="14" cy="13.4" rx="3.2" ry="1.3"></ellipse>
	<path class="stem" d="M14 13.4V7.2"></path>
	<rect class="knob" x="12.4" y="4" width="3.2" height="3.2"></rect>
</svg>

<style>
	svg {
		flex: none;
	}

	.frame {
		fill: var(--ground);
		stroke: var(--line);
		stroke-width: 1.5;
	}

	.ring,
	.stem {
		fill: none;
		stroke: var(--accent);
		stroke-width: 1.3;
	}

	.ring.dim {
		stroke: var(--accent-2);
	}

	.knob {
		fill: var(--accent);
	}
</style>
