<script lang="ts">
  // Preview of the KeyFraps layer. Its frames hold colour (premultiplied) over alpha; a shader joins
  // the halves. Mounted only while the overlay is switched on, so otherwise it costs nothing.
  import { onMount } from "svelte";

  type Rect = { x: number; y: number; w: number; h: number };
  let { main, src, startS, rect, videoW, videoH }: { main: HTMLVideoElement; src: string; startS: number; rect: Rect; videoW: number; videoH: number } = $props();

  let boxW = $state(0), boxH = $state(0);
  // The picture area inside the letterboxed <video>.
  let scale = $derived(Math.min(boxW / videoW, boxH / videoH) || 0);
  let ov: HTMLVideoElement;
  let canvas: HTMLCanvasElement;
  let visible = $state(false);

  const DRIFT_SEEK = 0.15;
  const VERT = `attribute vec2 p; varying vec2 uv; void main() { uv = vec2(p.x, 1.0 - p.y); gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0); }`;
  // `e` is half a texel of the full frame: keeps linear filtering from bleeding across the halves.
  const FRAG = `precision mediump float; varying vec2 uv; uniform sampler2D t; uniform float e;
    void main() {
      float y = clamp(uv.y * 0.5, e, 0.5 - e);
      float a = texture2D(t, vec2(uv.x, y + 0.5)).r;
      gl_FragColor = vec4(min(texture2D(t, vec2(uv.x, y)).rgb, a), a);
    }`;

  onMount(() => {
    const gl = canvas.getContext("webgl", { premultipliedAlpha: true });
    if (!gl) return;
    const prog = gl.createProgram()!;
    for (const [type, code] of [[gl.VERTEX_SHADER, VERT], [gl.FRAGMENT_SHADER, FRAG]] as const) {
      const s = gl.createShader(type)!;
      gl.shaderSource(s, code);
      gl.compileShader(s);
      gl.attachShader(prog, s);
    }
    gl.linkProgram(prog);
    gl.useProgram(prog);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    for (const p of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, p, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    const e = gl.getUniformLocation(prog, "e");

    function draw() {
      const w = ov.videoWidth, h = ov.videoHeight >> 1;
      if (!gl || !h || ov.readyState < 2) return;
      if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; gl.viewport(0, 0, w, h); }
      gl.uniform1f(e, 0.25 / h);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB, gl.RGB, gl.UNSIGNED_BYTE, ov);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    }

    function sync() {
      const t = main.currentTime - startS;
      visible = ov.readyState >= 1 && t >= -0.001 && t < ov.duration;
      if (!visible) { ov.pause(); return; }
      if (main.paused) {
        ov.pause();
        // The extra millisecond keeps rounding from landing on the previous frame.
        if (Math.abs(ov.currentTime - t - 0.001) > 0.002) ov.currentTime = t + 0.001;
        return;
      }
      if (ov.paused) ov.play().catch(() => {});
      if (ov.seeking) return;
      const drift = ov.currentTime - t;
      if (Math.abs(drift) > DRIFT_SEEK) ov.currentTime = t;
      // Small offsets are corrected by running slightly faster or slower.
      else ov.playbackRate = main.playbackRate * (1 - Math.max(-0.1, Math.min(0.1, drift)));
    }

    let mainCb = 0, ovCb = 0;
    const onMain = () => { sync(); mainCb = main.requestVideoFrameCallback(onMain); };
    const onOv = () => { draw(); ovCb = ov.requestVideoFrameCallback(onOv); };
    const redraw = () => { sync(); draw(); };
    const mainEvents = ["play", "pause", "seeking", "seeked", "ratechange"];
    const ovEvents = ["loadeddata", "seeked"];
    for (const n of mainEvents) main.addEventListener(n, sync);
    for (const n of ovEvents) ov.addEventListener(n, redraw);
    mainCb = main.requestVideoFrameCallback(onMain);
    ovCb = ov.requestVideoFrameCallback(onOv);
    ov.src = src;

    return () => {
      main.cancelVideoFrameCallback(mainCb);
      ov.cancelVideoFrameCallback(ovCb);
      for (const n of mainEvents) main.removeEventListener(n, sync);
      for (const n of ovEvents) ov.removeEventListener(n, redraw);
      ov.pause();
      ov.removeAttribute("src");
      ov.load();
      gl.getExtension("WEBGL_lose_context")?.loseContext();
    };
  });
</script>

<div class="fit" bind:clientWidth={boxW} bind:clientHeight={boxH}>
  <div class="pic" style="left:{(boxW - videoW * scale) / 2}px;top:{(boxH - videoH * scale) / 2}px;width:{videoW * scale}px;height:{videoH * scale}px">
    <canvas bind:this={canvas} style="left:{rect.x * scale}px;top:{rect.y * scale}px;width:{rect.w * scale}px;height:{rect.h * scale}px" style:visibility={visible ? "visible" : "hidden"}></canvas>
  </div>
  <!-- svelte-ignore a11y_media_has_caption -->
  <video bind:this={ov} class="source" crossorigin="anonymous" muted playsinline preload="auto"></video>
</div>

<style>
  .fit { position: absolute; inset: 0; pointer-events: none; }
  .pic { position: absolute; overflow: hidden; }
  canvas { position: absolute; }
  /* Kept rendered (not display:none) so that its frame callbacks fire. */
  .source { position: absolute; left: 0; top: 0; width: 1px !important; height: 1px !important; opacity: 0; }
</style>
