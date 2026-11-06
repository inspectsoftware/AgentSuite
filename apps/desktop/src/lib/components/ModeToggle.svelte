<script lang="ts">
	import { suite } from '../suite.svelte';
	import Icon from './Icon.svelte';
</script>

<!-- The Border as the terrain of agents (3D) or as the graph of entities and links (2D). -->
<div class="mode" role="group" aria-label="Show The Border as">
	<button type="button" class="btn" aria-pressed={suite.mapMode === '3d'} title="Agents as peaks, their memories on the slopes (T)" onclick={() => suite.setMapMode('3d')}
		><Icon name="map" />Terrain</button
	>
	<button type="button" class="btn" aria-pressed={suite.mapMode === '2d'} title="Entities and their links (T)" onclick={() => suite.setMapMode('2d')}><Icon name="graph" />Graph</button>
</div>

<style>
	.mode {
		display: inline-flex;
	}

	.mode .btn + .btn {
		margin-left: -1px;
	}

	.mode .btn[aria-pressed='true'] {
		position: relative;
		z-index: 1;
	}
</style>
