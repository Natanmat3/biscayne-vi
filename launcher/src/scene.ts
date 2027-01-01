// Biscayne Bay architectural horizon backdrop drawn from the theme's --sky-* tokens.
// Minimal geometric skyline, telemetry meridian arcs, and restrained water reflections.
const towers: [number, number, number][] = [
  [168, 42, 54],
  [216, 56, 86],
  [278, 38, 66],
  [324, 62, 114],
  [394, 48, 148],
  [448, 64, 96],
  [518, 44, 166],
  [568, 72, 122],
  [646, 52, 82],
  [704, 66, 108],
  [776, 48, 74],
  [830, 58, 52],
]
const shore = 354

function bay(): string {
  const windows = towers
    .filter(([, , height]) => height >= 74)
    .flatMap(([x, width, height]) => {
      const cols = Math.max(2, Math.floor((width - 14) / 14))
      return Array.from({ length: cols * 2 }, (_, idx) => {
        const col = idx % cols
        const row = Math.floor(idx / cols)
        if ((x + col + row * 3) % 3 === 0) return ''
        return `<rect x="${x + 10 + col * 13}" y="${shore - height + 14 + row * 18}" width="4" height="8" rx="1"/>`
      })
    })
    .filter(Boolean)

  const glints = [320, 240, 270, 170, 195, 118, 82]
    .map((width, at) => `<rect x="${540 - width / 2 + (at % 2 === 0 ? -10 : 12)}" y="${shore + 12 + at * 14}" width="${width}" height="3" rx="1.5"/>`)

  const gridLines = [110, 190, 270]
    .map(y => `<line x1="0" y1="${y}" x2="1040" y2="${y}" stroke="currentColor" stroke-opacity="0.06" stroke-width="1"/>`)

  return `<svg class="scene-bay" viewBox="0 0 1040 470" preserveAspectRatio="xMidYMax slice">
    <defs>
      <linearGradient id="sea" x1="0" y1="0" x2="0" y2="1">
        <stop class="sea-far" offset="0"/>
        <stop class="sea-near" offset="1"/>
      </linearGradient>
    </defs>
    <g class="cloud">${gridLines.join('')}</g>
    <circle class="sun" cx="540" cy="316" r="118" fill-opacity="0.16"/>
    <circle class="sun" cx="540" cy="316" r="72" fill-opacity="0.32"/>
    <path class="cloud" d="M180 354 A360 360 0 0 1 900 354" fill="none" stroke="currentColor" stroke-opacity="0.12" stroke-width="1.5" stroke-dasharray="6 8"/>
    <path class="cloud" d="M290 354 A250 250 0 0 1 790 354" fill="none" stroke="currentColor" stroke-opacity="0.16" stroke-width="1"/>
    <g class="town">
      ${towers.map(([x, width, height]) => `<rect x="${x}" y="${shore - height}" width="${width}" height="${height}" rx="1.5"/>`).join('')}
      <rect x="-900" y="${shore - 12}" width="2840" height="12"/>
    </g>
    <g class="lit">${windows.join('')}</g>
    <rect fill="url(#sea)" x="-900" y="${shore}" width="2840" height="116"/>
    <g class="glint">${glints.join('')}</g>
    <g class="near">
      <path d="M-900 470 L-900 398 L160 398 L220 426 L380 426 L420 470 Z" opacity="0.55"/>
      <path d="M1940 470 L1940 392 L890 392 L820 424 L690 424 L650 470 Z" opacity="0.55"/>
    </g>
    <g class="nearer">
      <rect x="0" y="${shore - 1}" width="1040" height="2" opacity="0.45"/>
    </g>
  </svg>`
}

export function scene(): string {
  return `<div class="scene" aria-hidden="true">${bay()}</div>`
}
