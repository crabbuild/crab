import { usePathname } from "next/navigation"
import styles from "./wave.module.css"

const rows = 72
const home = { shift: 0, peak: 123, shoulder: 236, depth: 60, tail: 359 }

function waveProfile(pathname: string) {
  if (pathname === "/") return home

  // A stable shape per route keeps the static export and hydration in sync.
  // Bound the crest to the area that stays clear of the mobile actions.
  let seed = 0
  for (const char of pathname) {
    seed = Math.imul(seed ^ char.charCodeAt(0), 16_777_619)
  }
  return {
    shift: (seed & 255) - 175,
    peak: 116 + ((seed >>> 8) & 63),
    shoulder: 192 + ((seed >>> 14) & 127),
    depth: 34 + ((seed >>> 21) & 31),
    tail: 260 + 3 * (seed >>> 26),
  }
}

// Each dotted curve is one row of the surface. Shift the two crests in
// opposite directions to give the wave depth without rendering individual dots.
function contour(i: number, wave: typeof home) {
  const bend = Math.round(wave.depth * Math.sin((i * Math.PI) / rows))
  const x = 102 + Math.round(wave.shift / 2) + 2 * i + bend
  const y = wave.shoulder + 5 * i - bend
  const ridge = 415 + wave.shift + 4 * i
  const peak = wave.peak + 7 * i + bend
  const reach = Math.round(wave.shift / 4)
  return `M-820 590 C0 590 ${x - 162} ${y} ${x} ${y} C${x + 115 + reach} ${y} ${ridge - 142 - reach} ${peak} ${ridge} ${peak} S850 ${wave.tail + 4 * i} 1220 ${143 + 6 * i}`
}

// The glow reuses the base contours so both layers stay aligned as they move.
export function WaveDots({ highlight = false }: { highlight?: boolean }) {
  const wave = waveProfile(usePathname())
  return (
    <svg className={styles.swell} viewBox="0 0 600 540" aria-hidden="true">
      {!highlight && (
        <defs>
          <linearGradient
            id="wave-dots"
            gradientUnits="userSpaceOnUse"
            x1="-340"
            x2="1220"
          >
            <stop stopColor="var(--ocean)" stopOpacity="0" />
            <stop offset=".2" stopColor="var(--ocean)" stopOpacity=".16" />
            <stop offset=".34" stopColor="var(--ocean)" />
            <stop offset=".49" stopColor="var(--crest)" />
            <stop offset=".71" stopColor="var(--ocean)" />
            <stop offset="1" stopColor="var(--ocean)" stopOpacity="0" />
          </linearGradient>
          <g
            fill="none"
            id="wave-surface"
            strokeLinecap="round"
            strokeDasharray=".01 6.5"
          >
            {Array.from({ length: rows }, (_, i) => (
              <path
                key={i}
                d={contour(i, wave)}
                opacity={(0.4 + i / 140).toFixed(2)}
                strokeWidth={`calc(${(1.7 + i / 57).toFixed(2)}px + var(--boost, 0px))`}
              />
            ))}
          </g>
        </defs>
      )}
      <use href="#wave-surface" stroke="url(#wave-dots)" />
    </svg>
  )
}
