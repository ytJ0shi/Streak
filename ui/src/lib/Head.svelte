<script lang="ts">
  let { title, sub }: { title: string; sub: string } = $props();
</script>
<div style="padding:4px 4px 2px"><h1 class="h1">{title}</h1><div class="sub" style="margin-top:2px">{sub}</div></div>
