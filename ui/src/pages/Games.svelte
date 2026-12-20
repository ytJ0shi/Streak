<script lang="ts">
  import Card from "../lib/Card.svelte";
  import Head from "../lib/Head.svelte";
  import Toggle from "../lib/Toggle.svelte";
  import Icon from "../lib/Icon.svelte";
  import { st } from "../lib/state.svelte";
  import { cs2CfgStatus, cs2InstallCfg, type EventAction, type Cs2CfgStatus } from "../lib/api";
  import { onMount } from "svelte";
  let cfgSt = $state<Cs2CfgStatus | null>(null);
  let busy = $state(false), err = $state(""), wasInstalled = $state(false);
  const refresh = () => cs2CfgStatus().then((s) => (cfgSt = s)).catch(() => {});
  onMount(() => { refresh(); const t = setInterval(refresh, 5000); return () => clearInterval(t); });
  async function install() {
    busy = true; err = "";
    try { cfgSt = await cs2InstallCfg(); wasInstalled = true; } catch (e) { err = String(e); }
    busy = false;
  }
  const cfg = $derived(st.cfg!);
  let game = $state<"cs2" | "fortnite">("cs2");
  const g = $derived(cfg.games[game]);
  const FN_STATE: Record<string, string> = { off: "Off", waiting: "Waiting for a match", in_match: "In a match", won: "Victory", dead: "Eliminated" };
  const FN_EVENTS = ["kill", "multikill", "death", "victory"];
  const ALL_EVENTS: ["kill" | "headshot" | "multikill" | "ace" | "death" | "victory", string, string, string][] = [
    ["kill", "Kill", "Every confirmed kill", "kill"],
    ["headshot", "Headshot", "Kill by headshot", "headshot"],
    ["multikill", "Multikill", "2+ kills in a short streak", "multikill"],
    ["ace", "Ace", "5 kills in a round", "multikill"],
    ["death", "Death", "When you are killed", "death"],
    ["victory", "Victory Royale", "When you win the match", "flag"],
  ];
  const EVENTS = $derived(game === "fortnite" ? ALL_EVENTS.filter((e) => FN_EVENTS.includes(e[0])) : ALL_EVENTS.filter((e) => e[0] !== "victory"));
  const ACTIONS: [EventAction, string][] = [["Off", "Off"], ["Marker", "Marker"], ["AutoSave", "Auto-save"]];
  const pct = (v: number, lo: number, hi: number) => ((v - lo) / (hi - lo)) * 100;
</script>
<Head title="Games" sub="Per-game events and timing." />
<div class="row" style="gap:8px"><button class="chip" class:on={game === "cs2"} onclick={() => (game = "cs2")}><Icon n="kill" size={14} />CS2</button><button class="chip" class:on={game === "fortnite"} onclick={() => (game = "fortnite")}><Icon n="kill" size={14} />Fortnite</button><span class="sub">More games later.</span></div>
<div class="grid2">
  <Card title="Auto-marked events" sub="Marker is shown in clips saved by hotkey. Auto-save also saves a clip." tight>
    <div class="row-set" style="padding:10px 0"><div class="tx"><b>{game === "cs2" ? "CS2" : "Fortnite"} events</b><span>{game === "cs2" ? "Use Game State Integration" : "Match log + on-screen elimination counter"}</span></div><Toggle bind:checked={g.enabled} label="Game events" /></div>
    {#each EVENTS as [key, name, desc, ic]}
      <div class="row-set" style="padding:10px 0;opacity:{g.enabled ? 1 : 0.45}">
        <span class="tico" style="width:32px;height:32px;color:var(--t1)"><Icon n={ic} size={16} /></span>
        <div class="tx"><b>{name}</b><span>{desc}</span></div>
        <div class="seg">{#each ACTIONS as [a, label]}<button class:on={g[key] === a} disabled={!g.enabled} onclick={() => (g[key] = a)}>{label}</button>{/each}</div>
      </div>
    {/each}
    <div class="sub" style="font-size:11.5px;margin-top:6px">Auto-save writes a clip during play. On weaker PCs this can cause brief frame drops; use Marker to save only by hotkey.</div>
  </Card>
  <div class="col" style="gap:12px">
    {#if game === "fortnite"}
    <Card title="Fortnite detection" sub="Match state comes from Fortnite's log file; kills are read from the on-screen elimination counter. Nothing touches the game.">
      {#if st.status}
        {@const fs = st.status.fortnite_state ?? "off"}
        <div class="note {fs !== 'off' ? 'ok' : ''}" style="align-items:center"><Icon n={fs !== "off" ? "check" : "alert"} />
          <div style="flex:1"><b style="color:var(--t1);font-weight:600">{FN_STATE[fs] ?? "Off"}</b>
          <div class="sub" style="margin-top:1px">Kills are only read while you are alive in a match.</div></div>
          <span class="tag {fs !== 'off' ? 'ok' : 'warn'}">{fs !== "off" ? "Active" : "Inactive"}</span></div>
      {:else}<div class="sub">Start the recorder to see the detection status.</div>{/if}
      <div style="margin-top:12px"><div class="row" style="justify-content:space-between"><span style="font-size:13px;font-weight:500">HUD scale</span><span class="num" style="font-weight:700">{cfg.games.fortnite_hud_scale} %</span></div>
        <input class="rng" type="range" min="50" max="150" step="5" aria-label="HUD scale" bind:value={cfg.games.fortnite_hud_scale} style="--v:{pct(cfg.games.fortnite_hud_scale, 50, 150)}%" />
        <div class="sub" style="font-size:11.5px">Match Fortnite's HUD Scale setting (Settings, Game, HUD).</div></div>
    </Card>
    {:else}
    <Card title="CS2 integration" sub="Game State Integration lets CS2 tell Streak about kills.">
      {#if st.status}
        <div class="note {st.status.cs2_events ? 'ok' : ''}" style="align-items:center"><Icon n={st.status.cs2_events ? "check" : "alert"} />
          <div style="flex:1"><b style="color:var(--t1);font-weight:600">{st.status.cs2_events ? "Listening for CS2 events" : "Not installed"}</b>
          <div class="sub" style="margin-top:1px">{st.status.cs2_events ? `Port ${cfg.games.gsi.port}` : "Kills and deaths can't be detected until it is set up."}</div></div>
          <span class="tag {st.status.cs2_events ? 'ok' : 'warn'}">{st.status.cs2_events ? "Active" : "Inactive"}</span></div>
      {/if}
      {#if cfgSt}
        <div class="row" style="gap:10px;margin-top:10px;align-items:center">
          <div style="flex:1;min-width:0"><b style="color:var(--t1);font-weight:600;font-size:13px">{cfgSt.installed ? "Config installed" : cfgSt.cs2Found ? "Config not installed" : "CS2 not found"}</b>
            <div class="sub" style="margin-top:1px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title={cfgSt.cfgPath ?? ""}>
              {cfgSt.installed ? `Installed at ${cfgSt.cfgPath}` : cfgSt.cs2Found ? "Not installed" : "Install CS2 via Steam, then reopen this page."}</div>
            {#if wasInstalled && cfgSt.cs2Running}<div class="sub" style="color:var(--t1)">Restart CS2 to activate.</div>{/if}
            {#if err}<div class="sub" style="color:var(--bad,#FF6B6B)">{err}</div>{/if}</div>
          {#if cfgSt.cs2Found}<button class="btn sm" disabled={busy} onclick={install}>{cfgSt.installed ? "Repair" : "Install"}</button>{/if}
        </div>
      {/if}
      {#if !st.status}<div class="sub">Start the recorder to see the integration status. Listener port: {cfg.games.gsi.port}.</div>{/if}
    </Card>
    {/if}
    <Card title="Clip timing" sub="For auto-saved clips.">
      <div class="col" style="gap:12px">
        <div><div class="row" style="justify-content:space-between"><span style="font-size:13px;font-weight:500">Seconds before event</span><span class="num" style="font-weight:700">{g.pre_seconds} s</span></div>
          <input class="rng" type="range" min="1" max="120" aria-label="Before" bind:value={g.pre_seconds} style="--v:{pct(g.pre_seconds, 1, 120)}%" /></div>
        <div><div class="row" style="justify-content:space-between"><span style="font-size:13px;font-weight:500">Seconds after event</span><span class="num" style="font-weight:700">{g.post_seconds} s</span></div>
          <input class="rng" type="range" min="0" max="60" aria-label="After" bind:value={g.post_seconds} style="--v:{pct(g.post_seconds, 0, 60)}%" /></div>
        <div><div class="row" style="justify-content:space-between"><span style="font-size:13px;font-weight:500">Streak-merge window</span><span class="num" style="font-weight:700">{g.merge_seconds} s</span></div>
          <input class="rng" type="range" min="1" max="30" aria-label="Merge" bind:value={g.merge_seconds} style="--v:{pct(g.merge_seconds, 1, 30)}%" />
          <div class="sub" style="font-size:11.5px">Events within {g.merge_seconds} s are merged into one clip.</div></div>
      </div>
    </Card>
  </div>
</div>
