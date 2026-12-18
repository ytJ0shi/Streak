<script lang="ts">
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import Icon from "../lib/Icon.svelte";
  import { st } from "../lib/state.svelte";
  import type { EventAction } from "../lib/api";
  const cfg = $derived(st.cfg!);
  const cs2 = $derived(cfg.games.cs2);
  const EVENTS: ["kill" | "headshot" | "multikill" | "ace" | "death", string, string, string][] = [
    ["kill", "Kill", "Every confirmed kill", "kill"],
    ["headshot", "Headshot", "Kill by headshot", "headshot"],
    ["multikill", "Multikill", "2+ kills in a short streak", "multikill"],
    ["ace", "Ace", "5 kills in a round", "multikill"],
    ["death", "Death", "When you are killed", "death"],
  ];
  const ACTIONS: [EventAction, string][] = [["Off", "Off"], ["Marker", "Marker"], ["AutoSave", "Auto-save"]];
  const pct = (v: number, lo: number, hi: number) => ((v - lo) / (hi - lo)) * 100;
</script>
<Head title="Games" sub="Per-game events and timing." />
<div class="row" style="gap:8px"><button class="chip on"><Icon n="kill" size={14} />CS2</button><span class="sub">More games later.</span></div>
<div class="grid2">
  <Card title="Auto-marked events" sub="Marker is shown in clips saved by hotkey. Auto-save also saves a clip." tight>
    <div class="row-set" style="padding:10px 0"><div class="tx"><b>CS2 events</b><span>Use Game State Integration</span></div><Toggle bind:checked={cs2.enabled} label="CS2 events" /></div>
    {#each EVENTS as [key, name, desc, ic]}
      <div class="row-set" style="padding:10px 0;opacity:{cs2.enabled ? 1 : 0.45}">
        <span class="tico" style="width:32px;height:32px;color:var(--t1)"><Icon n={ic} size={16} /></span>
        <div class="tx"><b>{name}</b><span>{desc}</span></div>
        <div class="seg">{#each ACTIONS as [a, label]}<button class:on={cs2[key] === a} disabled={!cs2.enabled} onclick={() => (cs2[key] = a)}>{label}</button>{/each}</div>
      </div>
    {/each}
  </Card>
  <div class="col" style="gap:12px">
    <Card title="CS2 integration" sub="Game State Integration lets CS2 tell Streak about kills.">
      {#if st.status}
        <div class="note {st.status.cs2_events ? 'ok' : ''}" style="align-items:center"><Icon n={st.status.cs2_events ? "check" : "alert"} />
          <div style="flex:1"><b style="color:var(--t1);font-weight:600">{st.status.cs2_events ? "Listening for CS2 events" : "Not installed"}</b>
          <div class="sub" style="margin-top:1px">{st.status.cs2_events ? `Port ${cfg.games.gsi.port}` : "Kills and deaths can't be detected until it is set up."}</div></div>
          <span class="tag {st.status.cs2_events ? 'ok' : 'warn'}">{st.status.cs2_events ? "Active" : "Inactive"}</span></div>
      {:else}<div class="sub">Start the recorder to see the integration status. Listener port: {cfg.games.gsi.port}.</div>{/if}
    </Card>
    <Card title="Clip timing" sub="For auto-saved clips.">
      <div class="col" style="gap:12px">
        <div><div class="row" style="justify-content:space-between"><span style="font-size:13px;font-weight:500">Seconds before event</span><span class="num" style="font-weight:700">{cs2.pre_seconds} s</span></div>
          <input class="rng" type="range" min="1" max="120" aria-label="Before" bind:value={cs2.pre_seconds} style="--v:{pct(cs2.pre_seconds, 1, 120)}%" /></div>
        <div><div class="row" style="justify-content:space-between"><span style="font-size:13px;font-weight:500">Seconds after event</span><span class="num" style="font-weight:700">{cs2.post_seconds} s</span></div>
          <input class="rng" type="range" min="0" max="60" aria-label="After" bind:value={cs2.post_seconds} style="--v:{pct(cs2.post_seconds, 0, 60)}%" /></div>
        <div><div class="row" style="justify-content:space-between"><span style="font-size:13px;font-weight:500">Streak-merge window</span><span class="num" style="font-weight:700">{cs2.merge_seconds} s</span></div>
          <input class="rng" type="range" min="1" max="30" aria-label="Merge" bind:value={cs2.merge_seconds} style="--v:{pct(cs2.merge_seconds, 1, 30)}%" />
          <div class="sub" style="font-size:11.5px">Events within {cs2.merge_seconds} s are merged into one clip.</div></div>
      </div>
    </Card>
  </div>
</div>
