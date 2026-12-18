<script lang="ts">
  import type { Snippet } from "svelte";
  let { title, sub = "", aside, children, tight = false }: { title: string; sub?: string; aside?: Snippet; children: Snippet; tight?: boolean } = $props();
</script>
<section class="glass md card" style={tight ? "padding-top:16px;padding-bottom:6px" : ""}>
  <div class="card-h"><div><h2 class="h2">{title}</h2>{#if sub}<div class="sub" style="margin-top:2px">{sub}</div>{/if}</div>{#if aside}{@render aside()}{/if}</div>
  {@render children()}
</section>
