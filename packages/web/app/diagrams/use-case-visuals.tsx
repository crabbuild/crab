import { useId } from "react"
import { transactions } from "@/app/use-cases/examples"

export function ScorePlot({ threshold }: { threshold: number }) {
  const x = threshold * 5 + 20
  return (
    <svg
      viewBox="0 0 540 154"
      role="img"
      aria-label={`Transaction scores at or above ${threshold} enter review. The upper row shows confirmed fraud. The lower row shows legitimate purchases.`}
      className="w-full"
    >
      <rect
        x={x}
        y="8"
        width={520 - x}
        height={112}
        fill="var(--primary)"
        opacity=".1"
      />
      {[0, 20, 40, 60, 80, 100].map((n) => (
        <g key={n}>
          <path
            d={`M${20 + 5 * n} 8v112`}
            stroke="var(--border)"
            strokeDasharray="3 4"
          />
          <text
            x={20 + n * 5}
            y="144"
            textAnchor="middle"
            fill="var(--muted-foreground)"
            className="font-mono text-base"
          >
            {n}
          </text>
        </g>
      ))}
      <path d="M20 40H520M20 88H520" stroke="var(--border)" />
      {transactions.map(({ score, fraud }) => {
        const queued = score >= threshold
        return (
          <g
            key={score}
            transform={`translate(${20 + score * 5} ${fraud ? 40 : 88})`}
          >
            <title>{`Score ${score} · ${fraud ? "Fraud" : "Legitimate"} · ${queued ? "Review" : "Pass"}`}</title>
            <circle r="7" fill={fraud ? "var(--signal)" : "var(--primary)"} />
            {queued !== fraud && (
              <circle
                r="11"
                stroke="currentColor"
                fill="none"
                strokeWidth="1.5"
              />
            )}
          </g>
        )
      })}
      <path d={`M${x} 8V120`} stroke="currentColor" strokeWidth="2" />
      <path d={`M${x - 6} 6h12l-6 9Z`} fill="currentColor" />
    </svg>
  )
}

// Shared edges keep the wireframe registered to the shot when switching layers.
const ridge =
  "M0 231L54 194 76 201 151 145 164 153 191 134 236 169 261 150 277 157 353 68 375 93 388 90 421 133 435 126 493 185 552 145 584 162 650 118 720 148"
const near =
  "M0 184L40 217 89 223 114 248 140 238 196 265 237 257 290 275 370 257 422 232 466 235 518 207 573 224 619 192 677 179 720 143"

export function RidgeShot({
  terrain,
  textures,
  lighting,
}: {
  terrain: boolean
  textures: boolean
  lighting: boolean
}) {
  const id = useId()
  const paint = (name: string) => `url(#${id}-${name})`
  return (
    <svg
      viewBox="0 0 720 340"
      className="block w-full [--dusk:#ffaf7d] [--mist:#b2f1f2] [--peak:#1b526d] [--valley:#07192e]"
      role="img"
      aria-label={
        terrain
          ? `Alpine pass preview with ${textures ? "rock surfaces" : "wireframe geometry"} and ${lighting ? "sunset lighting" : "flat lighting"}.`
          : "No terrain loaded. The shot shows only the camera grid."
      }
    >
      <defs>
        <linearGradient id={id + "-sky"} x2="0" y2="1">
          <stop stopColor="var(--peak)" />
          <stop offset=".39" stopColor="var(--mist)" />
          <stop
            offset=".7"
            stopColor={lighting ? "var(--dusk)" : "var(--mist)"}
          />
        </linearGradient>
        <linearGradient id={id + "-rock"} x2=".23" y2="1">
          <stop stopColor="var(--peak)" />
          <stop offset="1" stopColor="var(--valley)" />
        </linearGradient>
        <linearGradient id={id + "-ice"} x2=".3" y2="1">
          <stop stopColor={lighting ? "var(--dusk)" : "var(--mist)"} />
          <stop offset="1" stopColor="var(--peak)" />
        </linearGradient>
        <pattern
          id={id + "-grid"}
          patternUnits="userSpaceOnUse"
          width="32"
          height="32"
        >
          <path
            d="M32 0H0V32"
            fill="none"
            stroke="var(--mist)"
            strokeOpacity=".22"
          />
        </pattern>
        <clipPath id={id + "-front"}>
          <path d={near + "V340H0Z"} />
        </clipPath>
      </defs>
      <rect
        width="720"
        height="340"
        fill={terrain ? paint("sky") : "var(--valley)"}
      />
      {terrain && (
        <>
          {lighting && (
            <circle cx="545" cy="129" r="49" fill="var(--mist)" opacity=".88" />
          )}
          <path
            d="M0 151L35 142 80 176 135 139 166 165 194 159 254 126 302 161 402 114 470 153 533 108 567 146 612 121 698 163 720 165V340H0Z"
            fill="var(--peak)"
            opacity=".4"
          />
          <path
            d={ridge + "V340H0Z"}
            fill={paint("rock")}
            stroke="var(--mist)"
            strokeWidth="1"
          />
          {textures ? (
            <g fill={paint("ice")}>
              <path d="M353 68L375 93 388 90 421 133 435 126 493 185 460 169 448 175 403 143 416 159 394 147 366 112 370 139 339 204 357 129 344 107 353 81 313 127Z" />
              <path d="M277 157L326 100 306 145 283 162 248 214 214 247 234 215Z" />
              <path d="M191 134L236 169 261 150 277 157 247 179 211 211 215 182Z" />
              <path d="M151 145L164 153 110 226 124 193 68 222Z" />
              <path d="M493 185L552 145 522 193 578 163 650 118 619 163 563 211 441 222Z" />
              <path d="M315 151L282 231 273 220 306 177ZM395 164L425 190 401 181 380 208Z" />
              <path
                d="M353 68L375 93 387 90 400 108 382 99 384 104 360 82 353 94 343 92 320 112Z"
                fill="var(--mist)"
              />
            </g>
          ) : (
            <g fill="none" stroke="var(--mist)" opacity=".5">
              {Array.from({ length: 16 }, (_, i) => (
                <path key={i} d={ridge} transform={`translate(0 ${i * 10})`} />
              ))}
            </g>
          )}
          <path d={near + "V340H0Z"} fill="var(--valley)" />
          <g
            clipPath={paint("front")}
            fill="none"
            stroke="var(--mist)"
            strokeOpacity={textures ? 0.22 : 0.55}
            strokeWidth=".9"
          >
            {Array.from({ length: 14 }, (_, i) => (
              <path
                key={i}
                d={near}
                transform={`translate(${-i * 3} ${i * 10})`}
              />
            ))}
            {Array.from({ length: 32 }, (_, i) => (
              <path key={i} d={`M${i * 23} 150L${i * 36 - 180} 340`} />
            ))}
          </g>
        </>
      )}
      {(!textures || !terrain) && (
        <rect width="720" height="340" fill={paint("grid")} />
      )}
      <path
        d="M20 45V20H45M675 20H700V45M700 295V320H675M45 320H20V295"
        fill="none"
        stroke="var(--mist)"
        strokeWidth="2"
      />
      <path d="M351 170h18m-9-9v18" stroke="var(--mist)" strokeWidth="1.5" />
    </svg>
  )
}
