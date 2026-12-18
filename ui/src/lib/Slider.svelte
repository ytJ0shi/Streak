<script lang="ts">
  // value in 0..100 (percent along the track); callers map to real units.
  let { value = $bindable(), label }: { value: number; label: string } = $props();
</script>
<input class="rng" type="range" min="0" max="100" step="0.5" aria-label={label} bind:value style="--v:{value}%" />
