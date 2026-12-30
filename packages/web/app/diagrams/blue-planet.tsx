"use client"

import { BookMarked } from "lucide-react"
import { useId, useState } from "react"

const sites = [
  { name: "Harbour", total: 20, x: 121, y: 111, label: "translate(51 52)" },
  { name: "Lagoon", total: 10, x: 293, y: 204, label: "translate(157 223)" },
  { name: "Reef", total: 18, x: 439, y: 94, label: "translate(350 35)" },
]

function SurveyMap() {
  const id = useId()
  return (
    <svg
      viewBox="0 0 560 286"
      role="img"
      aria-label="Survey totals by site. Harbour 20, Lagoon 10, Reef 18."
      className="w-full bg-(--sea)"
    >
      <defs>
        <pattern
          id={id + "grid"}
          width="56"
          height="56"
          patternUnits="userSpaceOnUse"
          fill="none"
          stroke="var(--contour)"
        >
          <path d="M56 0H0V56" opacity=".36" />
          <path d="M0 4V0H4M56 52V56H52M52 0H56V4M4 56H0V52" />
        </pattern>
        <path
          id={id + "coast"}
          d="M-257-180C-143-162-193-65-97-57S-59 23 21 4 110 17 96 47 6 77-55 72-110 142-208 144-288 72-408 134Z"
        />
        <path
          id={id + "reef"}
          d="M-123 14C-93-31-55-7-13-25S68-63 112-21 67 5 31 30-30 61-66 42-126 47-123 14Z"
        />
        {["coast", "reef"].map((shape) => (
          <g id={id + shape + "Lines"} key={shape} stroke="var(--contour)">
            {Array.from({ length: 20 }, (_, i) => (
              <use
                key={i}
                href={"#" + id + shape}
                transform={`scale(${1 + i * 0.078})`}
                strokeWidth={i % 4 === 0 ? 1.1 : 0.65}
                opacity={i === 0 ? 1 : 0.8 - i * 0.024}
                fill={i === 0 ? "var(--shore)" : "none"}
              />
            )).reverse()}
          </g>
        ))}
      </defs>
      <use
        href={"#" + id + "coastLines"}
        transform="translate(56 106) rotate(-27) scale(1.04)"
      />
      <use
        href={"#" + id + "coastLines"}
        transform="translate(470 148) rotate(148) scale(1.12)"
      />
      <use
        href={"#" + id + "reefLines"}
        transform="translate(272 125) rotate(-35) scale(.46)"
      />
      <use
        href={"#" + id + "reefLines"}
        transform="translate(175 263) rotate(-13) scale(.28)"
      />
      <rect width="560" height="286" fill={`url(#${id}grid)`} />
      <g stroke="var(--primary)" fill="none">
        <path
          d="M121 111Q191 145 293 204T439 94"
          strokeDasharray="4 5"
          opacity=".8"
          strokeWidth="1.6"
        />
        <path d="M121 111l18-24m154 117-28 21M439 94l-21-24" />
      </g>
      {sites.map(({ name, total, x, y, label }) => (
        <g key={name} fill="var(--pin)">
          <circle cx={x} cy={y} r="13" opacity=".18" />
          <circle
            cx={x}
            cy={y}
            r="7"
            stroke="var(--background)"
            strokeWidth="3"
          />
          <g transform={label} fontSize="18" fontWeight="600">
            <rect
              width="127"
              height="36"
              rx="7"
              fill="var(--background)"
              stroke="var(--border)"
            />
            <text x="12" y="24" fill="var(--foreground)">
              {name}
            </text>
            <text
              x="115"
              y="24"
              textAnchor="end"
              fill="var(--primary)"
              fontFamily="var(--font-mono)"
            >
              {total}
            </text>
          </g>
        </g>
      ))}
    </svg>
  )
}

export function BluePlanet() {
  const [view, setView] = useState("Map")
  return (
    <figure className="overflow-hidden rounded-2xl border bg-background text-[clamp(.75rem,1.2vw,.85rem)] text-muted-foreground [--contour:#5ba5bd] [--pin:#c7451b] [--sea:#c3eef3] [--shore:#e8fafb] dark:[--contour:#47a4ba] dark:[--pin:#ff9566] dark:[--sea:#124a60] dark:[--shore:#153546]">
      <div className="flex items-center justify-between gap-1 px-3 py-2 font-mono font-medium sm:px-4">
        <span className="flex items-center gap-2">
          <BookMarked size={16} />
          crab/datasets
        </span>
        <div
          className="flex rounded-lg bg-muted p-0.5 text-xs"
          role="group"
          aria-label="Survey view"
        >
          {["Map", "SQL"].map((mode) => (
            <button
              key={mode}
              type="button"
              aria-pressed={view === mode}
              onClick={() => setView(mode)}
              className="cursor-pointer rounded-md border border-transparent px-2.5 py-1.5 hover:text-foreground aria-pressed:border-border aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs"
            >
              {mode}
            </button>
          ))}
        </div>
      </div>
      <div className="grid aspect-560/286 items-center border-y bg-muted">
        {view === "Map" ? (
          <SurveyMap />
        ) : (
          <div className="mx-auto font-mono text-[clamp(.6875rem,2.8vw,1rem)] leading-relaxed text-foreground">
            <pre>
              <b className="text-primary">SELECT</b> site, SUM(sightings){" "}
              <b className="text-primary">AS</b> total{"\n"}
              <b className="text-primary">FROM</b> data{"\n"}
              <b className="text-primary">GROUP BY</b> site{"\n"}
              <b className="text-primary">ORDER BY</b> site
            </pre>
            <div className="mt-3 flex justify-between border-t pt-3 text-muted-foreground">
              {sites.map(({ name, total }) => (
                <span key={name}>
                  {name} <strong className="text-foreground">{total}</strong>
                </span>
              ))}
            </div>
          </div>
        )}
      </div>
      <figcaption className="flex flex-wrap justify-between gap-1 px-3 py-3 sm:px-4">
        <strong className="text-foreground">Blue Planet survey</strong>
        <span>48 sightings · 3 sites</span>
      </figcaption>
    </figure>
  )
}
