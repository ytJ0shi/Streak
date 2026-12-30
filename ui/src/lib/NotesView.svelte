<script lang="ts">
  import { parse, type Span } from "./changelog";
  let { text }: { text: string } = $props();
  const blocks = $derived(parse(text));
</script>

{#snippet inline(spans: Span[])}
  {#each spans as s}{#if s.kind === "bold"}<b>{s.text}</b>{:else if s.kind === "code"}<code>{s.text}</code>{:else}{s.text}{/if}{/each}
{/snippet}

<div class="notes">
  {#each blocks as b}
    {#if b.kind === "heading"}<h3>{@render inline(b.spans)}</h3>
    {:else if b.kind === "list"}<ul>{#each b.items as item}<li>{@render inline(item)}</li>{/each}</ul>
    {:else}<p>{@render inline(b.spans)}</p>{/if}
  {/each}
</div>

<style>
  .notes { color: var(--t2, var(--t1)); font-size: 13px; line-height: 1.5; overflow-wrap: anywhere; user-select: text; }
  h3 { margin: 12px 0 6px; font-size: 13px; color: var(--t1); }
  h3:first-child { margin-top: 0; }
  ul { margin: 0; padding-left: 18px; }
  li { margin: 3px 0; }
  p { margin: 6px 0; }
  b { color: var(--t1); }
</style>
