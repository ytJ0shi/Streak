<script lang="ts">
  let { n, size = 18 }: { n: string; size?: number } = $props();
</script>
<svg class="ic" width={size} height={size}><use href="#i-{n}" /></svg>
