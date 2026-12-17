# Streak UI kit (Tauri 2 / WebView2)
- tokens.css — all design tokens as CSS custom properties (colour, glass, radii, spacing, shadows, type, motion). Accent option B (Ember): override --accent-a/b/c/ink.
- components.css — window chrome, glass panels, buttons, chips, segmented, switch, range, clip card, toast, skeleton…
- icons-sprite.svg + icons/*.svg — 24 px grid, 1.75 px stroke, currentColor. Use: <svg class="ic"><use href="icons-sprite.svg#i-kill"/></svg>
- streak-app-{256,32,16}.svg, streak-tray-{idle,buffering,saving}.svg

Window: Tauri `transparent: true` + Mica/Acrylic (window-vibrancy); keep `.win{background:transparent}` in the real app and drop the `--wallpaper`.
Video preview and thumbnails use --solid-0 and are never under glass. backdrop-filter is real; all motion collapses under prefers-reduced-motion.
