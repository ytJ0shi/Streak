<script lang="ts">
  let { checked = $bindable(), label, disabled = false, onchange }: { checked: boolean; label: string; disabled?: boolean; onchange?: (v: boolean) => void } = $props();
</script>
<input class="sw" type="checkbox" aria-label={label} bind:checked {disabled} onchange={(e) => onchange?.(e.currentTarget.checked)} />
