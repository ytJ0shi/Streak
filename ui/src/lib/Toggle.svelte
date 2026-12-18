<script lang="ts">
  let { checked = $bindable(), label, disabled = false }: { checked: boolean; label: string; disabled?: boolean } = $props();
</script>
<input class="sw" type="checkbox" aria-label={label} bind:checked {disabled} />
